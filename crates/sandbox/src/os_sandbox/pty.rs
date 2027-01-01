use super::*;

use super::exec::{maybe_start_scoped_proxy, prepare_command, prepare_env_with_tmp};
use super::policy::{PreparedPolicy, build_policy_and_pins, map_sandbox_error};
use super::utf8::{strip_trailing_incomplete_utf8, truncate_combined_utf8};

#[derive(Debug, Clone)]
pub struct SandboxedPtyOutput {
    pub exit_code: i32,
    pub output: String,
    pub timed_out: bool,
    pub cancelled: bool,
    pub truncated: bool,
    pub duration_ms: u64,
}

fn collect_pty_session(
    session: rightkit_sandbox::PtySession,
    start: Instant,
    timeout: Duration,
    max_output_bytes: usize,
    cancel: &Option<tokio::sync::watch::Receiver<bool>>,
    owner: &mut tokio::sync::oneshot::Receiver<()>,
) -> CoreResult<SandboxedPtyOutput> {
    let mut timed_out = false;
    let mut cancelled = false;
    let exit_status = loop {
        if cancel.as_ref().is_some_and(|rx| *rx.borrow())
            || !matches!(owner.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty))
        {
            cancelled = true;
            break None;
        }
        if let Some(st) = session.wait_exit(Duration::from_millis(15)).map_err(CoreError::Io)? {
            break Some(st);
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            break None;
        }
    };
    if !cancelled && !timed_out {
        std::thread::sleep(Duration::from_millis(20));
    }
    let raw = session.output();
    // `PtySession::drop` executes `kill_tree()` once; calling it explicitly above as well
    // ran the staged SIGTERM/SIGKILL/session-wait teardown twice on every timeout/cancel.
    drop(session);

    let truncated = raw.len() > max_output_bytes;
    let kept = if truncated {
        strip_trailing_incomplete_utf8(&raw[..max_output_bytes])
    } else {
        &raw
    };
    let mut output = String::from_utf8_lossy(kept).into_owned();
    if truncated
        && let Some(last) = output.char_indices().next_back()
        && last.1 == '\u{FFFD}'
    {
        output.truncate(last.0);
    }
    Ok(SandboxedPtyOutput {
        exit_code: exit_status.and_then(|s| s.code()).unwrap_or(1),
        output,
        timed_out,
        cancelled,
        truncated,
        duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

/// Returns `true` for host/runner secret environment variables that MUST NOT leak
/// into tool child shells (`bash_pty`, `mux_session`, `tmux`, `rmux`), while
/// preserving per-challenge runtime bridge variables (e.g. `TSEC_LOCAL_SUBMIT_NONCE`)
/// and safe metadata.
pub fn should_strip_secret_env_key(key: &str) -> bool {
    let u = key.to_ascii_uppercase();
    if matches!(
        u.as_str(),
        "TSEC_LOCAL_SUBMIT_NONCE"
            | "TSEC_LOCAL_SUBMIT_URL"
            | "TSEC_CURRENT_ROUND"
            | "TSEC_OFFLINE"
    ) {
        return false;
    }
    let is_runner_secret = (u.starts_with("QIOQIO_") || u.starts_with("TSEC_"))
        && (u.ends_with("_KEY")
            || u.ends_with("_KEYS")
            || u.ends_with("_TOKEN")
            || u.ends_with("_SECRET")
            || u.ends_with("_KEYCHAIN_FILE"));
    is_runner_secret
        || matches!(
            u.as_str(),
            "ANTHROPIC_API_KEY"
                | "ANTHROPIC_AUTH_TOKEN"
                | "OPENAI_API_KEY"
                | "DEEPSEEK_API_KEY"
                | "BIGMODEL_API_KEY"
                | "ZHIPU_API_KEY"
                | "ZHIPUAI_API_KEY"
                | "GEMINI_API_KEY"
                | "GOOGLE_API_KEY"
                | "OPENROUTER_API_KEY"
                | "OPEN_ROUTER_API_KEY"
                | "GROQ_API_KEY"
                | "MOONSHOT_API_KEY"
                | "MINIMAX_API_KEY"
                | "XAI_API_KEY"
                | "COHERE_API_KEY"
                | "MISTRAL_API_KEY"
                | "TAVILY_API_KEY"
                | "BRAVE_API_KEY"
                | "EXA_API_KEY"
                | "TSEC_TOKEN"
                | "BENCHMARK_TOKEN"
                | "AWS_SECRET_ACCESS_KEY"
                | "AWS_SESSION_TOKEN"
                | "GITHUB_TOKEN"
                | "GH_TOKEN"
        )
}

/// Runs a shell command in an unconfined PTY (`SandboxMode::Off`, e.g. `--no-sandbox` or
/// inside an outer container boundary), retaining timeout, cancellation, and UTF-8 capping.
#[allow(clippy::too_many_arguments)]
pub async fn run_local_unsandboxed_pty(
    command: String,
    cwd: PathBuf,
    env_map: BTreeMap<String, String>,
    timeout_ms: u64,
    max_output_bytes: usize,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> CoreResult<SandboxedPtyOutput> {
    let mut eff_env: BTreeMap<String, String> = std::env::vars()
        .filter(|(k, _)| !should_strip_secret_env_key(k))
        .collect();
    for (k, v) in env_map {
        if !should_strip_secret_env_key(&k) {
            eff_env.insert(k, v);
        }
    }
    let args = vec!["-c".to_owned(), command];
    let cmd = prepare_command("bash", &args, &cwd, &eff_env);
    let sandbox = Sandbox::new(ResourceAuthority::new(ResourceProfile::Expanded));
    let (_lifetime, mut owner) = tokio::sync::oneshot::channel::<()>();

    tokio::task::spawn_blocking(move || -> CoreResult<SandboxedPtyOutput> {
        let start = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);
        match sandbox.spawn_pty(None, cmd, PtySize { rows: 24, cols: 120 }) {
            Ok(session) => collect_pty_session(session, start, timeout, max_output_bytes, &cancel, &mut owner),
            Err(PtyError::Io(e)) => Err(CoreError::Io(e)),
            Err(other) => Err(CoreError::Sandbox(other.to_string())),
        }
    })
    .await
    .map_err(|e| CoreError::Sandbox(format!("unsandboxed PTY task failed: {e}")))?
}

#[allow(clippy::too_many_arguments)]
pub async fn run_local_sandboxed_pty(
    command: String,
    workspace_root: PathBuf,
    work_dir: PathBuf,
    cwd: PathBuf,
    env_map: BTreeMap<String, String>,
    timeout_ms: u64,
    max_output_bytes: usize,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
    cfg: LocalSandboxConfig,
) -> CoreResult<SandboxedPtyOutput> {
    let owned_tmp = ScopedSandboxTempDir::create()?;
    let owned_proxy = maybe_start_scoped_proxy(false, &cfg).await?;
    let mut sanitized_env = env_map;
    if cfg.fail_closed {
        sanitized_env.retain(|k, _| !should_strip_secret_env_key(k));
    }
    let eff_env = prepare_env_with_tmp(&sanitized_env, owned_tmp.path(), owned_proxy.as_ref());

    let sandbox = Sandbox::new(ResourceAuthority::new(ResourceProfile::Expanded));
    let writable = [work_dir.clone()];
    let default_denied: Vec<PathBuf> = if cfg.fail_closed {
        let mut d = Vec::new();
        if let Some(home) = std::env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
        {
            let qh = std::env::var_os("QIOQIO_HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            d.extend(crate::toolchain_caches::credential_deny_read_paths(&home, qh.as_deref()));
        }
        d
    } else {
        Vec::new()
    };
    let inputs = SandboxPolicyInputs {
        workspace_root: &workspace_root,
        work_dir: &work_dir,
        writable_paths: &writable,
        denied_paths: &default_denied,
        extra_read_paths: &[],
        network_allowed: false,
        read_only_rootfs: false,
        tmp_dir: Some(owned_tmp.path()),
        cfg: &cfg,
    };
    let PreparedPolicy {
        policy,
        pins,
        read_roots: _,
        write_roots: _,
    } = build_policy_and_pins(&sandbox, &inputs, &eff_env)?;
    let args = vec!["-c".to_owned(), command];
    let cmd = prepare_command("bash", &args, &cwd, &eff_env);
    let fail_closed = cfg.fail_closed;
    let (_lifetime, mut owner) = tokio::sync::oneshot::channel::<()>();

    tokio::task::spawn_blocking(move || -> CoreResult<SandboxedPtyOutput> {
        let _tmp = owned_tmp;
        let _pins = pins;
        let start = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);

        match sandbox.spawn_pty(Some(&policy), cmd.clone(), PtySize { rows: 24, cols: 120 }) {
            Ok(session) => collect_pty_session(session, start, timeout, max_output_bytes, &cancel, &mut owner),
            // Cross-platform Windows fallback: AppContainer PTY unsupported -> spawn confined piped child
            Err(PtyError::Sandbox(SandboxError::Unsupported(_))) => {
                let child = sandbox
                    .spawn(&policy, cmd)
                    .map_err(|e| map_sandbox_error(e, fail_closed, "bash"))?;
                let out = child
                    .wait_with_output_capped(timeout, max_output_bytes)
                    .map_err(CoreError::Io)?;
                let (stdout, stderr, truncated) =
                    truncate_combined_utf8(out.stdout, out.stderr, out.truncated, Some(max_output_bytes));
                let mut output = stdout;
                if !stderr.is_empty() {
                    if !output.is_empty() && !output.ends_with('\n') {
                        output.push('\n');
                    }
                    output.push_str(&stderr);
                }
                Ok(SandboxedPtyOutput {
                    exit_code: out.status.and_then(|s| s.code()).unwrap_or(1),
                    output,
                    timed_out: out.timed_out,
                    cancelled: cancel.as_ref().is_some_and(|rx| *rx.borrow()),
                    truncated,
                    duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                })
            }
            Err(PtyError::Sandbox(e)) => Err(map_sandbox_error(e, fail_closed, "bash")),
            Err(PtyError::Io(e)) => Err(CoreError::Io(e)),
            Err(other) => Err(CoreError::Sandbox(other.to_string())),
        }
    })
    .await
    .map_err(|e| CoreError::Sandbox(format!("sandboxed PTY task failed: {e}")))?
}
