//! Persistent stateful Python 3 REPL tool (`python_repl`).
//!
//! Provides a low-friction scratchpad where variables, imports, and helper functions survive across
//! calls over JSON-line stdin/stdout framing (no shell quoting or heredoc overhead). Intended to
//! let reasoning models verify calculations, encoding/decoding, byte transforms, and quick
//! hypotheses directly instead of performing manual mental simulation.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::error::ToolError;
use crate::fs_tools::build_object_schema;
use crate::mux_session::kill_unix_process_group;

const DEFAULT_SESSION_ID: &str = "default";
const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 60_000;
const MAX_SESSIONS: usize = 4;
const MAX_STDOUT_CHARS: usize = 16_384;
const MAX_STDERR_CHARS: usize = 8_192;
const MAX_RESULT_CHARS: usize = 4_096;

const PY_WORKER_SCRIPT: &str = r#"
import ast, io, json, os, sys, traceback

proto_out = os.fdopen(os.dup(1), "w", encoding="utf-8", buffering=1)
os.dup2(2, 1)
ns = {"__name__": "__main__"}
MAX_OUT = 16384
MAX_ERR = 8192
MAX_RES = 4096

def clip(s, lim):
    if len(s) <= lim:
        return s, False
    return s[:lim] + f"\n...[truncated {len(s) - lim} chars]", True

for raw_line in sys.stdin:
    raw_line = raw_line.strip()
    if not raw_line:
        continue
    try:
        req = json.loads(raw_line)
    except Exception as exc:
        proto_out.write(json.dumps({"ok": False, "error": f"invalid request: {exc}"}) + "\n")
        proto_out.flush()
        continue
    code = req.get("code", "")
    buf_out = io.StringIO()
    buf_err = io.StringIO()
    old_out, old_err = sys.stdout, sys.stderr
    sys.stdout, sys.stderr = buf_out, buf_err
    ok = True
    result_repr = None
    err_text = None
    exited = False
    try:
        tree = ast.parse(code, "<python_repl>", "exec")
        last_expr = None
        if tree.body and isinstance(tree.body[-1], ast.Expr):
            last_expr = ast.Expression(tree.body.pop().value)
        if tree.body:
            exec(compile(tree, "<python_repl>", "exec"), ns, ns)
        if last_expr is not None:
            val = eval(compile(last_expr, "<python_repl>", "eval"), ns, ns)
            if val is not None:
                result_repr = repr(val)
    except SystemExit as exc:
        ok = exc.code in (None, 0)
        exited = True
        if not ok:
            err_text = f"SystemExit: {exc.code}"
    except BaseException:
        ok = False
        err_text = traceback.format_exc()
    finally:
        sys.stdout, sys.stderr = old_out, old_err

    out_s, out_t = clip(buf_out.getvalue(), MAX_OUT)
    err_s, err_t = clip(buf_err.getvalue(), MAX_ERR)
    res_s = None
    res_t = False
    if result_repr is not None:
        res_s, res_t = clip(result_repr, MAX_RES)
    resp = {
        "ok": ok,
        "stdout": out_s,
        "stderr": err_s,
        "result": res_s,
        "error": err_text,
        "truncated": out_t or err_t or res_t,
        "exited": exited,
    }
    proto_out.write(json.dumps(resp, ensure_ascii=False) + "\n")
    proto_out.flush()
    if exited:
        break
"#;

#[derive(Debug, Deserialize)]
struct PythonReplArgs {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
struct WorkerRequest<'a> {
    code: &'a str,
}

#[derive(Debug, Deserialize)]
struct WorkerResponse {
    ok: bool,
    #[serde(default)]
    stdout: String,
    #[serde(default)]
    stderr: String,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    exited: bool,
}

struct WorkerProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    work_dir: PathBuf,
    last_used: Instant,
}

impl WorkerProc {
    async fn spawn(work_dir: &Path) -> Result<Self, String> {
        let mut cmd = Command::new("python3");
        cmd.arg("-u")
            .arg("-c")
            .arg(PY_WORKER_SCRIPT)
            .current_dir(work_dir)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (k, _) in std::env::vars() {
            if qioqio_sandbox::should_strip_secret_env_key(&k) {
                cmd.env_remove(&k);
            }
        }
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn python3 REPL worker: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "python3 worker stdin unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "python3 worker stdout unavailable".to_owned())?;
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            work_dir: work_dir.to_path_buf(),
            last_used: Instant::now(),
        })
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    async fn kill_now(&mut self) {
        if let Some(pid) = self.child.id() {
            kill_unix_process_group(pid);
        }
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }

    async fn eval(&mut self, code: &str, timeout: Duration) -> Result<WorkerResponse, EvalFailure> {
        self.last_used = Instant::now();
        let mut payload = serde_json::to_string(&WorkerRequest { code })
            .map_err(|e| EvalFailure::Io(format!("encode failed: {e}")))?;
        payload.push('\n');

        let fut = async {
            self.stdin
                .write_all(payload.as_bytes())
                .await
                .map_err(|e| EvalFailure::Io(format!("write failed: {e}")))?;
            self.stdin
                .flush()
                .await
                .map_err(|e| EvalFailure::Io(format!("flush failed: {e}")))?;
            let mut line = String::new();
            let n = self
                .stdout
                .read_line(&mut line)
                .await
                .map_err(|e| EvalFailure::Io(format!("read failed: {e}")))?;
            if n == 0 {
                return Err(EvalFailure::Exited);
            }
            serde_json::from_str::<WorkerResponse>(line.trim())
                .map_err(|e| EvalFailure::Io(format!("invalid worker reply: {e}")))
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| EvalFailure::TimedOut)?
    }
}

impl Drop for WorkerProc {
    fn drop(&mut self) {
        if let Some(pid) = self.child.id() {
            kill_unix_process_group(pid);
        }
        let _ = self.child.start_kill();
    }
}

enum EvalFailure {
    TimedOut,
    Exited,
    Io(String),
}

fn validate_repl_session_id(raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ToolError::InvalidInput {
            tool: "python_repl".to_owned(),
            message: "session_id must be 1..=32 ASCII alphanumeric, '_' or '-' characters"
                .to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

fn format_worker_output(resp: &WorkerResponse) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !resp.stdout.is_empty() {
        parts.push(resp.stdout.trim_end_matches('\n').to_owned());
    }
    if let Some(res) = &resp.result
        && !res.is_empty()
    {
        parts.push(format!("=> {res}"));
    }
    if !resp.stderr.is_empty() {
        parts.push(format!("[stderr]\n{}", resp.stderr.trim_end_matches('\n')));
    }
    if let Some(err) = &resp.error
        && !err.is_empty()
    {
        parts.push(err.trim_end_matches('\n').to_owned());
    }
    if parts.is_empty() {
        "(ok, no output)".to_owned()
    } else {
        parts.join("\n")
    }
}

/// Persistent stateful Python 3 REPL tool with automatic timeout kill/reset and drop cleanup.
#[derive(Clone)]
pub struct PythonReplTool {
    allow_local_process: bool,
    sessions: Arc<Mutex<HashMap<String, WorkerProc>>>,
}

impl Default for PythonReplTool {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PythonReplTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PythonReplTool")
            .field("allow_local_process", &self.allow_local_process)
            .finish()
    }
}

impl PythonReplTool {
    pub fn new() -> Self {
        Self {
            allow_local_process: false,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Permits spawning persistent local `python3` worker processes (enabled only outside
    /// `StrictUntrusted` / remote Docker sandbox boundaries).
    pub fn with_allow_local_process(mut self, enabled: bool) -> Self {
        self.allow_local_process = enabled;
        self
    }
}

#[async_trait]
impl Tool for PythonReplTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "code",
                    json!({
                        "type": "string",
                        "description": "Python 3 snippet to execute in the persistent REPL namespace (trailing expression values print automatically). Omit only when reset=true."
                    }),
                ),
                (
                    "reset",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Restart the Python worker with a fresh namespace before executing `code` (if provided)."
                    }),
                ),
                (
                    "session_id",
                    json!({
                        "type": "string",
                        "default": DEFAULT_SESSION_ID,
                        "description": "Named persistent namespace (1..=32 ASCII alphanumeric/'_'/'-' chars; defaults to \"default\")."
                    }),
                ),
                (
                    "timeout_ms",
                    json!({
                        "type": "integer",
                        "minimum": MIN_TIMEOUT_MS,
                        "maximum": MAX_TIMEOUT_MS,
                        "default": DEFAULT_TIMEOUT_MS,
                        "description": "Execution timeout in milliseconds (clamped to 100..=60000ms)."
                    }),
                ),
            ],
            &[],
        );
        ToolSpec::new(
            "python_repl",
            "Execute Python 3 snippets in a fast persistent stateful REPL (variables, imports, and helpers persist across calls). Prefer this over mental simulation or shell heredocs for math, encoding/decoding, byte/hex transforms, and quick script probes.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["exec".to_owned(), "python".to_owned(), "repl".to_owned()])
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
                tool: "python_repl".to_owned(),
                action: "execute Python code".to_owned(),
            }
            .into());
        }
        if !self.allow_local_process {
            return Err(ToolError::Sandbox(
                "python_repl is disabled under strict sandbox isolation; use bash_pty instead"
                    .to_owned(),
            )
            .into());
        }

        let parsed: PythonReplArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "python_repl".to_owned(),
                message: e.to_string(),
            })?;
        let sid = match parsed.session_id.as_deref() {
            Some(raw) => validate_repl_session_id(raw)?,
            None => DEFAULT_SESSION_ID.to_owned(),
        };
        let code = parsed.code.as_deref().unwrap_or("");
        if code.trim().is_empty() && !parsed.reset {
            return Err(ToolError::InvalidInput {
                tool: "python_repl".to_owned(),
                message: "provide non-empty `code` or set `reset: true`".to_owned(),
            }
            .into());
        }
        let timeout_ms = parsed
            .timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
        let timeout = Duration::from_millis(timeout_ms);

        let key = format!("{}::{sid}", ctx.session_id);
        let started = Instant::now();
        let mut sessions = self.sessions.lock().await;

        if parsed.reset
            && let Some(mut old) = sessions.remove(&key)
        {
            old.kill_now().await;
        }
        if code.trim().is_empty() {
            return Ok(ToolOutput::ok(format!("python_repl session '{sid}' reset"))
                .with_metadata("session_id", json!(sid))
                .with_metadata("reset", json!(true)));
        }

        let needs_spawn = match sessions.get_mut(&key) {
            Some(worker) => !worker.is_alive() || worker.work_dir != ctx.work_dir,
            None => true,
        };
        if needs_spawn {
            if let Some(mut old) = sessions.remove(&key) {
                old.kill_now().await;
            }
            while sessions.len() >= MAX_SESSIONS {
                let oldest_key = sessions
                    .iter()
                    .min_by_key(|(_, w)| w.last_used)
                    .map(|(k, _)| k.clone());
                if let Some(ok) = oldest_key
                    && let Some(mut evicted) = sessions.remove(&ok)
                {
                    evicted.kill_now().await;
                } else {
                    break;
                }
            }
            let worker = WorkerProc::spawn(&ctx.work_dir)
                .await
                .map_err(ToolError::Sandbox)?;
            sessions.insert(key.clone(), worker);
        }

        let mut cancel_rx = ctx.cancel.clone();
        let cancel_fut = async move {
            match cancel_rx.as_mut() {
                Some(rx) => {
                    if *rx.borrow() {
                        return;
                    }
                    let _ = rx.wait_for(|v| *v).await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        let eval_res = {
            let worker = sessions.get_mut(&key).expect("worker just inserted");
            tokio::select! {
                res = worker.eval(code, timeout) => res,
                () = cancel_fut => {
                    worker.kill_now().await;
                    sessions.remove(&key);
                    return Err(ToolError::Cancelled.into());
                }
            }
        };

        let duration_ms = started.elapsed().as_millis() as u64;
        match eval_res {
            Ok(resp) => {
                if resp.exited
                    && let Some(mut w) = sessions.remove(&key)
                {
                    w.kill_now().await;
                }
                let text = format_worker_output(&resp);
                let out = if resp.ok {
                    ToolOutput::ok(text)
                } else {
                    ToolOutput::err(text)
                };
                Ok(out
                    .with_metadata("session_id", json!(sid))
                    .with_metadata("duration_ms", json!(duration_ms))
                    .with_metadata("truncated", json!(resp.truncated))
                    .with_metadata("max_stdout_chars", json!(MAX_STDOUT_CHARS))
                    .with_metadata("max_stderr_chars", json!(MAX_STDERR_CHARS))
                    .with_metadata("max_result_chars", json!(MAX_RESULT_CHARS)))
            }
            Err(EvalFailure::TimedOut) => {
                if let Some(mut w) = sessions.remove(&key) {
                    w.kill_now().await;
                }
                Ok(ToolOutput::err(format!(
                    "[python_repl timed out after {timeout_ms}ms; worker killed and reset]"
                ))
                .with_metadata("session_id", json!(sid))
                .with_metadata("timed_out", json!(true))
                .with_metadata("duration_ms", json!(duration_ms)))
            }
            Err(EvalFailure::Exited) => {
                if let Some(mut w) = sessions.remove(&key) {
                    w.kill_now().await;
                }
                Ok(ToolOutput::err(
                    "[python_repl worker exited unexpectedly; session reset for next call]",
                )
                .with_metadata("session_id", json!(sid))
                .with_metadata("duration_ms", json!(duration_ms)))
            }
            Err(EvalFailure::Io(msg)) => {
                if let Some(mut w) = sessions.remove(&key) {
                    w.kill_now().await;
                }
                Ok(
                    ToolOutput::err(format!("[python_repl I/O error: {msg}; session reset]"))
                        .with_metadata("session_id", json!(sid))
                        .with_metadata("duration_ms", json!(duration_ms)),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, SessionId};

    fn test_ctx(dir: &Path) -> ToolContext {
        ToolContext::new(
            SessionId::from("sess-repl"),
            AgentId::from("tester"),
            dir.to_path_buf(),
        )
    }

    #[tokio::test]
    async fn python_repl_persists_state_handles_errors_resets_and_recovers_from_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path());
        let tool = PythonReplTool::new().with_allow_local_process(true);

        // 1. State persists across calls and trailing expression auto-prints.
        let r1 = tool
            .execute(json!({"code": "import hashlib\nx = 21 * 2\nx"}), &ctx)
            .await
            .unwrap();
        assert!(!r1.is_error, "call 1 failed: {}", r1.content);
        assert!(r1.content.contains("=> 42"), "got: {}", r1.content);

        let r2 = tool
            .execute(
                json!({"code": "print('val:', x)\nhashlib.sha256(b'ok').hexdigest()[:8]"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!r2.is_error, "call 2 failed: {}", r2.content);
        assert!(r2.content.contains("val: 42"));
        assert!(r2.content.contains("=> '2689367b'"));

        // 2. Runtime exception reports traceback without losing existing state.
        let r_err = tool
            .execute(json!({"code": "1 / 0"}), &ctx)
            .await
            .unwrap();
        assert!(r_err.is_error);
        assert!(r_err.content.contains("ZeroDivisionError"));

        let r3 = tool.execute(json!({"code": "x + 1"}), &ctx).await.unwrap();
        assert!(!r3.is_error);
        assert!(r3.content.contains("=> 43"));

        // 3. Explicit reset clears namespace.
        let r_reset = tool
            .execute(json!({"reset": true, "code": "'x' in globals()"}), &ctx)
            .await
            .unwrap();
        assert!(!r_reset.is_error);
        assert!(r_reset.content.contains("=> False"));

        // 4. Timeout kills hung worker and next call recovers cleanly.
        let r_to = tool
            .execute(
                json!({"code": "import time; time.sleep(5)", "timeout_ms": 200}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(r_to.is_error);
        assert!(r_to.content.contains("timed out"));

        let r_after = tool.execute(json!({"code": "2 + 3"}), &ctx).await.unwrap();
        assert!(!r_after.is_error);
        assert!(r_after.content.contains("=> 5"));
    }

    #[tokio::test]
    async fn python_repl_refuses_execution_when_sandbox_disallows_local_process() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path());
        let tool = PythonReplTool::new();
        let err = tool
            .execute(json!({"code": "1 + 1"}), &ctx)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("strict sandbox"));
    }

    #[tokio::test]
    async fn python_repl_enforces_read_only_and_strips_secret_env() {
        let tmp = tempfile::tempdir().unwrap();
        let ro_ctx = test_ctx(tmp.path()).with_read_only(true);
        let tool = PythonReplTool::new().with_allow_local_process(true);
        let err = tool
            .execute(json!({"code": "1 + 1"}), &ro_ctx)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("read-only") || err.to_string().contains("read_only"),
            "unexpected error: {err}"
        );

        let rw_ctx = test_ctx(tmp.path());
        let res = tool
            .execute(
                json!({
                    "code": "import json, os\njson.dumps(sorted(os.environ.keys()))"
                }),
                &rw_ctx,
            )
            .await
            .unwrap();
        assert!(!res.is_error, "env probe failed: {}", res.content);
        let leaked: Vec<String> = std::env::vars()
            .filter(|(k, _)| qioqio_sandbox::should_strip_secret_env_key(k))
            .filter(|(k, _)| res.content.contains(&format!("\"{k}\"")))
            .map(|(k, _)| k)
            .collect();
        assert!(
            leaked.is_empty(),
            "secret env vars must be stripped from python_repl worker: {leaked:?}"
        );
    }
}
