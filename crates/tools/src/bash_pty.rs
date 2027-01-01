use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
#[cfg(test)]
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{CoreResult, ExecRequest, Tool, ToolContext, ToolOutput, ToolSpec};
use qioqio_sandbox::{LocalSandboxConfig, run_local_sandboxed_pty, run_local_unsandboxed_pty};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::fs_tools::{build_object_schema, resolve_workspace_path};
use crate::mux_session::{
    AutoDetachConfig, BashRunOrDetach, MuxSessionManager, validate_tool_env_overrides,
};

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
    #[serde(default)]
    background: bool,
}

#[derive(Clone)]
pub struct BashPtyTool {
    unsandboxed_fallback: Arc<AtomicBool>,
    local_background_detach: bool,
    mux_detach: Option<(Arc<MuxSessionManager>, Arc<StdRwLock<AutoDetachConfig>>)>,
}

impl Default for BashPtyTool {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for BashPtyTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BashPtyTool")
            .field("unsandboxed_fallback", &self.unsandboxed_fallback())
            .field("local_background_detach", &self.local_background_detach)
            .field("mux_detach", &self.auto_detach_config())
            .finish()
    }
}

impl BashPtyTool {
    pub fn new() -> Self {
        Self {
            unsandboxed_fallback: Arc::new(AtomicBool::new(false)),
            local_background_detach: false,
            mux_detach: None,
        }
    }

    /// Opt-in unconfined PTY execution when `ToolContext.sandbox` is `None` (used only
    /// when `SandboxMode::Off` is explicitly selected, e.g. `--no-sandbox` or inside an
    /// outer container sandbox).
    pub fn with_unsandboxed_fallback(self, enabled: bool) -> Self {
        self.unsandboxed_fallback.store(enabled, Ordering::Relaxed);
        self
    }

    /// Live-updates whether `bash_pty` runs directly in the outer container/host PTY
    /// without going through `ToolContext.sandbox` (only enabled for `SandboxMode::Off`).
    pub fn set_unsandboxed_fallback(&self, enabled: bool) {
        self.unsandboxed_fallback.store(enabled, Ordering::Relaxed);
    }

    /// Allows `background: true` to detach through `mux_detach` even when a local host
    /// `SandboxProvider` (`SandboxKind::Local` or `SandboxKind::GitWorktree`, never Docker)
    /// is attached, avoiding forced `nohup ... &` workarounds in guard mode.
    pub fn with_local_background_detach(mut self, enabled: bool) -> Self {
        self.local_background_detach = enabled;
        self
    }

    /// Enables soft-timeout auto-detach and explicit `background: true` promotion into
    /// the session's `MuxSessionManager` (`bg_<n>`).
    pub fn with_mux_detach(
        mut self,
        mux: Arc<MuxSessionManager>,
        config: AutoDetachConfig,
    ) -> Self {
        self.mux_detach = Some((mux, Arc::new(StdRwLock::new(config))));
        self
    }

    /// Live-updates `AutoDetachConfig` on scenario hot-switches.
    pub fn set_auto_detach_config(&self, config: AutoDetachConfig) {
        if let Some((_, lock)) = &self.mux_detach
            && let Ok(mut guard) = lock.write()
        {
            *guard = config;
        }
    }

    pub fn unsandboxed_fallback(&self) -> bool {
        self.unsandboxed_fallback.load(Ordering::Relaxed)
    }

    pub fn auto_detach_config(&self) -> Option<AutoDetachConfig> {
        self.mux_detach
            .as_ref()
            .and_then(|(_, lock)| lock.read().ok().map(|g| *g))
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

#[async_trait]
impl Tool for BashPtyTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "background",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Launch immediately in background as a managed mux_session (bg_<n>) instead of waiting synchronously; status/completion is pushed via [Background Jobs]."
                    }),
                ),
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
                        "description": "Execution timeout in milliseconds (values above maximum are clamped to 300000ms)."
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

        let requested_timeout_ms = parsed.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if requested_timeout_ms == 0 {
            return Err(ToolError::InvalidInput {
                tool: "bash_pty".to_owned(),
                message: format!("timeout_ms must be >= 1 (max {MAX_TIMEOUT_MS})"),
            }
            .into());
        }
        let timeout_ms = requested_timeout_ms.min(MAX_TIMEOUT_MS);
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

        validate_tool_env_overrides("bash_pty", &parsed.env)?;
        let mut merged_env = ctx.env.clone();
        merged_env.extend(parsed.env);

        let unsandboxed_now = self.unsandboxed_fallback();
        let allow_local_bg_detach = parsed.background
            && self.local_background_detach
            && self.mux_detach.is_some()
            && ctx
                .sandbox_handle
                .as_ref()
                .is_some_and(|h| !matches!(h.kind, qioqio_core::SandboxKind::Docker));

        if let Some(provider) = &ctx.sandbox
            && !allow_local_bg_detach
            && (!unsandboxed_now
                || ctx
                    .sandbox_handle
                    .as_ref()
                    .is_some_and(|h| matches!(h.kind, qioqio_core::SandboxKind::Docker)))
        {
            if parsed.background {
                return Err(ToolError::InvalidInput {
                    tool: "bash_pty".to_owned(),
                    message: "background=true is not supported when an external SandboxProvider is active; use mux_session(action=\"new_session\") or run synchronously".to_owned(),
                }
                .into());
            }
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
        let live_detach = self
            .mux_detach
            .as_ref()
            .and_then(|(mux, lock)| lock.read().ok().map(|g| (mux, *g)));
        let pty_res = if (unsandboxed_now || allow_local_bg_detach)
            && let Some((mux, detach_cfg)) = live_detach
            && (parsed.background || detach_cfg.sync_detach_ms > 0)
        {
            match mux
                .run_or_detach_bash_for_session(
                    &parsed.command,
                    &resolved_cwd,
                    &merged_env,
                    timeout_ms,
                    max_output_bytes,
                    parsed.background,
                    detach_cfg,
                    cancel,
                    Some(ctx.session_id.as_str()),
                )
                .await?
            {
                BashRunOrDetach::Detached {
                    session_id,
                    initial_output,
                    elapsed_ms,
                    explicit_background,
                } => {
                    let mut body = initial_output;
                    if !body.is_empty() && !body.ends_with('\n') {
                        body.push('\n');
                    }
                    let mode_tag = if explicit_background {
                        "BACKGROUNDED"
                    } else {
                        "AUTO-DETACHED"
                    };
                    body.push_str(&format!(
                        "[{mode_tag} -> mux_session=\"{session_id}\" (running, {elapsed_ms}ms, session-scoped). \
                         Do NOT sleep/poll; continue orthogonal exploration now — progress/completion is pushed via [Background Jobs], \
                         or inspect/stop via mux_session(action=\"capture_pane\"|\"kill_session\", session_id=\"{session_id}\"). \
                         For cross-round persistent services/tunnels use mux_session(action=\"new_session\").]"
                    ));
                    return Ok(ToolOutput::ok(body)
                        .with_metadata("auto_detached", json!(true))
                        .with_metadata("explicit_background", json!(explicit_background))
                        .with_metadata("mux_session_id", json!(session_id))
                        .with_metadata("duration_ms", json!(elapsed_ms))
                        .with_metadata("sandbox", json!(false)));
                }
                BashRunOrDetach::Completed {
                    exit_code,
                    output,
                    duration_ms,
                    truncated,
                    timed_out,
                    cancelled,
                } => PtyRunResult {
                    exit_code,
                    output,
                    timed_out,
                    cancelled,
                    truncated,
                    duration_ms,
                },
            }
        } else {
            if parsed.background {
                return Err(ToolError::InvalidInput {
                    tool: "bash_pty".to_owned(),
                    message: "background=true requires unsandboxed mux auto-detach support; use mux_session(action=\"new_session\") or run synchronously".to_owned(),
                }
                .into());
            }
            let os_res = if unsandboxed_now {
                run_local_unsandboxed_pty(
                    parsed.command,
                    resolved_cwd,
                    merged_env,
                    timeout_ms,
                    max_output_bytes,
                    cancel,
                )
                .await?
            } else {
                run_local_sandboxed_pty(
                    parsed.command,
                    ctx.workspace_root.clone(),
                    ctx.work_dir.clone(),
                    resolved_cwd,
                    merged_env,
                    timeout_ms,
                    max_output_bytes,
                    cancel,
                    LocalSandboxConfig::default(),
                )
                .await?
            };
            PtyRunResult {
                exit_code: os_res.exit_code,
                output: os_res.output,
                timed_out: os_res.timed_out,
                cancelled: os_res.cancelled,
                truncated: os_res.truncated,
                duration_ms: os_res.duration_ms,
            }
        };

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
        {
            let recorded = sb.recorded.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].program, "bash");
            assert_eq!(recorded[0].args, vec!["-c", "echo hi"]);
            assert_eq!(recorded[0].env.get("FOO").map(String::as_str), Some("bar"));
        }

        // timeout_ms above MAX_TIMEOUT_MS is clamped cleanly instead of returning InvalidInput.
        let clamped_out = tool
            .execute(
                json!({"command": "echo clamped", "timeout_ms": MAX_TIMEOUT_MS + 120_000}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!clamped_out.is_error);
        let recorded = sb.recorded.lock().unwrap();
        assert_eq!(recorded[1].timeout_ms, Some(MAX_TIMEOUT_MS));
    }
}
