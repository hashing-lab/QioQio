use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use qioqio_core::{CoreResult, ExecRequest, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolsResult};
use crate::fs_tools::{build_object_schema, resolve_workspace_path};

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 65_536;
const MAX_OUTPUT_BYTES_CAP: usize = 1_048_576;

#[derive(Debug, Deserialize)]
struct BashPtyArgs {
    command: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    max_output_bytes: Option<usize>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BashPtyTool;

impl BashPtyTool {
    pub fn new() -> Self {
        Self
    }
}

struct PtyRunResult {
    exit_code: i32,
    output: String,
    timed_out: bool,
    cancelled: bool,
    truncated: bool,
    duration_ms: u64,
}

fn run_local_pty(
    command: String,
    cwd: PathBuf,
    env: BTreeMap<String, String>,
    timeout_ms: u64,
    max_output_bytes: usize,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> ToolsResult<PtyRunResult> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| ToolError::Sandbox(format!("failed to open PTY: {e}")))?;

    let mut cmd = CommandBuilder::new("bash");
    cmd.arg("-c");
    cmd.arg(&command);
    cmd.cwd(&cwd);
    for (k, v) in &env {
        cmd.env(k, v);
    }

    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| ToolError::Sandbox(format!("failed to spawn bash in PTY: {e}")))?;
    // Immediately drop slave so master reader observes EOF once child exits.
    drop(pair.slave);

    // Do NOT call pair.master.take_writer() unless sending stdin, because
    // UnixMasterWriter::drop injects `\n^D` into the PTY master.
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| ToolError::Sandbox(format!("failed to clone PTY reader: {e}")))?;

    let reader_handle = std::thread::spawn(move || {
        let mut captured = Vec::new();
        let mut truncated = false;
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if captured.len() < max_output_bytes {
                        let remaining = max_output_bytes - captured.len();
                        let take = n.min(remaining);
                        captured.extend_from_slice(&buf[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        (captured, truncated)
    });

    let start = Instant::now();
    let timeout = Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut cancelled = false;

    let status = loop {
        if cancel.as_ref().is_some_and(|rx| *rx.borrow()) {
            cancelled = true;
            let _ = child.kill();
            break child
                .wait()
                .map_err(|e| ToolError::Io(std::io::Error::other(e.to_string())))?;
        }

        if let Some(exit_status) = child
            .try_wait()
            .map_err(|e| ToolError::Io(std::io::Error::other(e.to_string())))?
        {
            break exit_status;
        }

        if start.elapsed() >= timeout {
            timed_out = true;
            let _ = child.kill();
            break child
                .wait()
                .map_err(|e| ToolError::Io(std::io::Error::other(e.to_string())))?;
        }

        std::thread::sleep(Duration::from_millis(15));
    };

    drop(pair.master);

    let (captured, truncated) = reader_handle.join().unwrap_or_else(|_| (Vec::new(), false));
    let output = String::from_utf8_lossy(&captured).into_owned();
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let exit_code = i32::try_from(status.exit_code()).unwrap_or(1);

    Ok(PtyRunResult {
        exit_code,
        output,
        timed_out,
        cancelled,
        truncated,
        duration_ms,
    })
}

#[async_trait]
impl Tool for BashPtyTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "command",
                    json!({
                        "type": "string",
                        "description": "Shell command to execute via bash -c."
                    }),
                ),
                (
                    "cwd",
                    json!({
                        "type": "string",
                        "description": "Working directory inside workspace (defaults to ToolContext.work_dir)."
                    }),
                ),
                (
                    "env",
                    json!({
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Additional environment variables for this command."
                    }),
                ),
                (
                    "max_output_bytes",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_OUTPUT_BYTES_CAP,
                        "default": DEFAULT_MAX_OUTPUT_BYTES,
                        "description": "Maximum captured output bytes before truncation."
                    }),
                ),
                (
                    "timeout_ms",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TIMEOUT_MS,
                        "default": DEFAULT_TIMEOUT_MS,
                        "description": "Execution timeout in milliseconds."
                    }),
                ),
            ],
            &["command"],
        );
        ToolSpec::new(
            "bash_pty",
            "Execute a shell command inside a workspace-bounded PTY or configured SandboxProvider.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["exec".to_owned(), "pty".to_owned(), "shell".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        if ctx.read_only {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: "bash_pty".to_owned(),
                action: "execute shell command".to_owned(),
            }
            .into());
        }

        let parsed: BashPtyArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "bash_pty".to_owned(),
                message: e.to_string(),
            })?;
        if parsed.command.trim().is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "bash_pty".to_owned(),
                message: "command must not be empty".to_owned(),
            }
            .into());
        }

        let timeout_ms = parsed.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
            return Err(ToolError::InvalidInput {
                tool: "bash_pty".to_owned(),
                message: format!("timeout_ms must be between 1 and {MAX_TIMEOUT_MS}"),
            }
            .into());
        }
        let max_output_bytes = parsed.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
        if max_output_bytes == 0 || max_output_bytes > MAX_OUTPUT_BYTES_CAP {
            return Err(ToolError::InvalidInput {
                tool: "bash_pty".to_owned(),
                message: format!(
                    "max_output_bytes must be between 1 and {MAX_OUTPUT_BYTES_CAP}"
                ),
            }
            .into());
        }

        let cwd_raw = parsed.cwd.as_deref().unwrap_or(".");
        let resolved_cwd = resolve_workspace_path("bash_pty", cwd_raw, ctx, false, false)?;
        if !fs::metadata(&resolved_cwd)?.is_dir() {
            return Err(ToolError::InvalidInput {
                tool: "bash_pty".to_owned(),
                message: format!("cwd '{}' is not a directory", cwd_raw),
            }
            .into());
        }

        let mut merged_env = ctx.env.clone();
        merged_env.extend(parsed.env);

        if let Some(provider) = &ctx.sandbox {
            let handle = ctx.sandbox_handle.as_ref().ok_or_else(|| {
                ToolError::Sandbox(
                    "SandboxProvider is configured on ToolContext without a SandboxHandle"
                        .to_owned(),
                )
            })?;
            let mut req = ExecRequest::new("bash", vec!["-c".to_owned(), parsed.command]);
            req.cwd = Some(resolved_cwd);
            req.env = merged_env;
            req.timeout_ms = Some(timeout_ms);
            req.max_output_bytes = Some(max_output_bytes);

            let exec_out = provider.exec(handle, req).await?;
            let is_error = exec_out.timed_out || exec_out.exit_code != 0;
            let mut combined = String::new();
            if !exec_out.stdout.is_empty() {
                combined.push_str(&exec_out.stdout);
            }
            if !exec_out.stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str("[stderr]\n");
                combined.push_str(&exec_out.stderr);
            }
            if exec_out.timed_out {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&format!("[timed out after {timeout_ms}ms]"));
            }
            if exec_out.truncated {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&format!("[output truncated at {max_output_bytes} bytes]"));
            }

            let out = if is_error {
                ToolOutput::err(combined)
            } else {
                ToolOutput::ok(combined)
            };
            return Ok(out
                .with_metadata("exit_code", json!(exec_out.exit_code))
                .with_metadata("timed_out", json!(exec_out.timed_out))
                .with_metadata("truncated", json!(exec_out.truncated))
                .with_metadata("duration_ms", json!(exec_out.duration_ms))
                .with_metadata("sandbox", json!(true)));
        }

        let cancel = ctx.cancel.clone();
        let pty_res = tokio::task::spawn_blocking(move || {
            run_local_pty(
                parsed.command,
                resolved_cwd,
                merged_env,
                timeout_ms,
                max_output_bytes,
                cancel,
            )
        })
        .await
        .map_err(|e| ToolError::Sandbox(format!("PTY blocking task failed: {e}")))??;

        if pty_res.cancelled {
            return Err(ToolError::Cancelled.into());
        }

        let mut text = pty_res.output;
        if pty_res.timed_out {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!("[timed out after {timeout_ms}ms]"));
        }
        if pty_res.truncated {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!("[output truncated at {max_output_bytes} bytes]"));
        }

        let is_error = pty_res.timed_out || pty_res.exit_code != 0;
        let out = if is_error {
            ToolOutput::err(text)
        } else {
            ToolOutput::ok(text)
        };
        Ok(out
            .with_metadata("exit_code", json!(pty_res.exit_code))
            .with_metadata("timed_out", json!(pty_res.timed_out))
            .with_metadata("truncated", json!(pty_res.truncated))
            .with_metadata("duration_ms", json!(pty_res.duration_ms))
            .with_metadata("sandbox", json!(false)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{
        AgentId, ExecOutput, SandboxHandle, SandboxKind, SandboxProvider, SandboxSpec, SessionId,
    };
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;
    use tokio::sync::watch;

    fn test_ctx(root: &Path) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
    }

    #[tokio::test]
    async fn bash_pty_runs_command_captures_output_and_exit_code() {
        let dir = tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let tool = BashPtyTool::new();

        let ok = tool
            .execute(json!({"command": "printf 'hello_pty'"}), &ctx)
            .await
            .unwrap();
        assert!(!ok.is_error);
        assert!(ok.content.contains("hello_pty"), "got: {:?}", ok.content);
        assert_eq!(ok.metadata["exit_code"], json!(0));
        assert_eq!(ok.metadata["timed_out"], json!(false));
        assert_eq!(ok.metadata["sandbox"], json!(false));

        let fail = tool
            .execute(json!({"command": "echo oops; exit 42"}), &ctx)
            .await
            .unwrap();
        assert!(fail.is_error);
        assert_eq!(fail.metadata["exit_code"], json!(42));
        assert!(fail.content.contains("oops"));
    }

    #[tokio::test]
    async fn bash_pty_timeout_and_truncation_without_deadlock() {
        let dir = tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let tool = BashPtyTool::new();

        let start = Instant::now();
        let timed = tool
            .execute(
                json!({"command": "exec sleep 30", "timeout_ms": 150}),
                &ctx,
            )
            .await
            .unwrap();
        let elapsed = start.elapsed();
        assert!(timed.is_error);
        assert_eq!(timed.metadata["timed_out"], json!(true));
        assert!(
            elapsed < Duration::from_secs(3),
            "timeout took too long: {elapsed:?}"
        );

        let trunc = tool
            .execute(
                json!({"command": "seq 1 5000", "max_output_bytes": 256}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!trunc.is_error);
        assert_eq!(trunc.metadata["truncated"], json!(true));
        assert!(trunc.content.contains("[output truncated at 256 bytes]"));
    }

    #[tokio::test]
    async fn bash_pty_cwd_traversal_readonly_and_cancellation() {
        let outer = tempdir().unwrap();
        let ws = outer.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let ctx = test_ctx(&ws);
        let tool = BashPtyTool::new();

        // cwd traversal rejected
        assert!(
            tool.execute(json!({"command": "pwd", "cwd": ".."}), &ctx)
                .await
                .is_err()
        );

        // read_only rejected
        let ro = ctx.clone().with_read_only(true);
        let err = tool
            .execute(json!({"command": "echo hi"}), &ro)
            .await
            .unwrap_err();
        assert!(matches!(err, qioqio_core::CoreError::SafetyViolation(_)));

        // cancellation aborts running command
        let (tx, rx) = watch::channel(false);
        let cancel_ctx = ctx.with_cancel(rx);
        let cancel_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = tx.send(true);
        });
        let res = tool
            .execute(
                json!({"command": "exec sleep 10", "timeout_ms": 5000}),
                &cancel_ctx,
            )
            .await;
        let _ = cancel_task.await;
        assert!(matches!(res, Err(qioqio_core::CoreError::Cancelled)));
    }

    struct MockSandbox {
        recorded: Mutex<Vec<ExecRequest>>,
    }

    #[async_trait]
    impl SandboxProvider for MockSandbox {
        fn kind(&self) -> SandboxKind {
            SandboxKind::Local
        }

        async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
            Ok(SandboxHandle {
                id: "mock".to_owned(),
                kind: SandboxKind::Local,
                workspace_root: spec.workspace_root.clone(),
                work_dir: spec.workspace_root.clone(),
                branch: None,
                container_id: None,
                writable_paths: spec.writable_paths.clone(),
                denied_paths: spec.denied_paths.clone(),
                network_allowed: false,
                metadata: BTreeMap::new(),
            })
        }

        async fn exec(&self, _handle: &SandboxHandle, req: ExecRequest) -> CoreResult<ExecOutput> {
            self.recorded.lock().unwrap().push(req);
            Ok(ExecOutput {
                exit_code: 0,
                stdout: "from_mock_sandbox\n".to_owned(),
                stderr: String::new(),
                duration_ms: 4,
                timed_out: false,
                truncated: false,
            })
        }

        async fn teardown(&self, _handle: &SandboxHandle) -> CoreResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn bash_pty_routes_to_sandbox_provider_when_configured() {
        let dir = tempdir().unwrap();
        let sb = Arc::new(MockSandbox {
            recorded: Mutex::new(Vec::new()),
        });
        let handle = SandboxHandle {
            id: "sb1".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            branch: None,
            container_id: None,
            writable_paths: vec![],
            denied_paths: vec![],
            network_allowed: false,
            metadata: BTreeMap::new(),
        };
        let tool = BashPtyTool::new();

        // Missing sandbox_handle must error cleanly
        let no_handle_ctx = test_ctx(dir.path()).with_sandbox(sb.clone());
        let missing_err = tool
            .execute(json!({"command": "echo hi"}), &no_handle_ctx)
            .await
            .unwrap_err();
        assert!(matches!(missing_err, qioqio_core::CoreError::Sandbox(_)));

        // With handle, routes via SandboxProvider::exec
        let ctx = no_handle_ctx.with_sandbox_handle(handle);
        let out = tool
            .execute(
                json!({"command": "echo hi", "env": {"FOO": "bar"}}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("from_mock_sandbox"));
        assert_eq!(out.metadata["sandbox"], json!(true));
        let recorded = sb.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].program, "bash");
        assert_eq!(recorded[0].args, vec!["-c", "echo hi"]);
        assert_eq!(recorded[0].env.get("FOO").map(String::as_str), Some("bar"));
    }
}
