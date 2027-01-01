use super::*;

use super::exec::{prepare_command, prepare_env_with_tmp};
use super::policy::{PreparedPolicy, build_policy_and_pins, map_sandbox_error};

/// Prepares a confined `SandboxPolicy`, private temp dir, optional proxy, and `SandboxCommand`
/// for external streaming CLIs (`GenericCliAdapter`).
pub async fn prepare_confined_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    inputs: &SandboxPolicyInputs<'_>,
) -> CoreResult<(
    Sandbox,
    SandboxPolicy,
    SandboxCommand,
    Vec<PinHandle>,
    ScopedSandboxTempDir,
    Option<ScopedNetProxy>,
)> {
    let tmp = ScopedSandboxTempDir::create()?;
    let proxy = maybe_start_scoped_proxy(inputs.network_allowed, inputs.cfg).await?;
    let eff_env = prepare_env_with_tmp(env_map, tmp.path(), proxy.as_ref());
    let sandbox = Sandbox::new(ResourceAuthority::new(ResourceProfile::Expanded));
    let mut eff_inputs = inputs.clone();
    eff_inputs.tmp_dir = Some(tmp.path());
    let PreparedPolicy {
        policy,
        pins,
        read_roots: _,
        write_roots: _,
    } = build_policy_and_pins(&sandbox, &eff_inputs, &eff_env)?;
    let cmd = prepare_command(program, args, cwd, &eff_env);
    Ok((sandbox, policy, cmd, pins, tmp, proxy))
}

#[derive(Debug, Clone)]
pub struct StreamingExecOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

/// Runs a command under the OS native sandbox, streaming stdout/stderr lines via `line_tx`
/// while supporting stdin prompt delivery, cancellation, and wall-clock timeout.
#[allow(clippy::too_many_arguments)]
pub async fn run_confined_streaming(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    stdin_data: Option<String>,
    max_wall_secs: u64,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    line_tx: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    inputs: &SandboxPolicyInputs<'_>,
) -> CoreResult<StreamingExecOutcome> {
    let (sandbox, policy, cmd, pins, tmp, proxy) =
        prepare_confined_command(program, args, cwd, env_map, inputs).await?;
    let fail_closed = inputs.cfg.fail_closed;
    let prog_owned = program.to_owned();
    // A cancelled executor can drop this future while the blocking worker is
    // still running. Closing the channel gives that worker its own drop signal.
    let (_lifetime, mut owner) = tokio::sync::oneshot::channel::<()>();

    tokio::task::spawn_blocking(move || -> CoreResult<StreamingExecOutcome> {
        let _pins = pins;
        let _tmp = tmp;
        let _proxy = proxy;

        let mut child = if stdin_data.is_some() {
            sandbox.spawn_piped(&policy, cmd)
        } else {
            sandbox.spawn(&policy, cmd)
        }
        .map_err(|e| map_sandbox_error(e, fail_closed, &prog_owned))?;

        if let Some(input) = stdin_data
            && let Some(mut stdin_writer) = child.take_stdin()
        {
            std::thread::spawn(move || {
                let _ = stdin_writer.write_all(input.as_bytes());
                let _ = stdin_writer.flush();
                drop(stdin_writer);
            });
        }

        let stdout = child.take_stdout();
        let stderr = child.take_stderr();

        let tx_out = line_tx.clone();
        let out_thread = std::thread::spawn(move || {
            let mut collected = String::new();
            if let Some(r) = stdout {
                use std::io::BufRead;
                for line in std::io::BufReader::new(r).lines().map_while(Result::ok) {
                    if !collected.is_empty() {
                        collected.push('\n');
                    }
                    collected.push_str(&line);
                    let _ = tx_out.send(("stdout".to_owned(), line));
                }
            }
            collected
        });

        let tx_err = line_tx;
        let err_thread = std::thread::spawn(move || {
            if let Some(r) = stderr {
                use std::io::BufRead;
                for line in std::io::BufReader::new(r).lines().map_while(Result::ok) {
                    let _ = tx_err.send(("stderr".to_owned(), line));
                }
            }
        });

        let started = Instant::now();
        let deadline = (max_wall_secs > 0).then(|| Duration::from_secs(max_wall_secs));
        let mut cancelled = false;
        let mut timed_out = false;

        loop {
            if *cancel_rx.borrow()
                || !matches!(owner.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty))
            {
                cancelled = true;
                let _ = child.terminate_tree_bounded(Duration::from_millis(500));
                break;
            }
            if let Some(limit) = deadline
                && started.elapsed() >= limit
            {
                timed_out = true;
                let _ = child.terminate_tree_bounded(Duration::from_millis(500));
                break;
            }
            if child.has_exited().map_err(CoreError::Io)?
                && out_thread.is_finished()
                && err_thread.is_finished()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        let exit_code = if cancelled || timed_out {
            -1
        } else {
            child
                .wait_with_output(Duration::from_millis(500))
                .ok()
                .and_then(|o| o.status)
                .and_then(|s| s.code())
                .unwrap_or(-1)
        };

        let drain_deadline = Instant::now() + Duration::from_millis(200);
        while (!out_thread.is_finished() || !err_thread.is_finished())
            && Instant::now() < drain_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let stdout_str = if out_thread.is_finished() {
            out_thread.join().unwrap_or_default()
        } else {
            String::new()
        };
        if err_thread.is_finished() {
            let _ = err_thread.join();
        }

        Ok(StreamingExecOutcome {
            exit_code,
            stdout: stdout_str,
            timed_out,
            cancelled,
        })
    })
    .await
    .map_err(|e| CoreError::Sandbox(format!("confined streaming task failed: {e}")))?
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn aborting_stream_owner_reaps_nonpersistent_child() {
        let tmp = tempfile::tempdir().unwrap();
        let work_dir = tmp.path().to_path_buf();
        let pid_file = work_dir.join("pid");
        let task = tokio::spawn(async move {
            let (_unused, cancel) = tokio::sync::watch::channel(false);
            let (lines, _rx) = tokio::sync::mpsc::unbounded_channel();
            let config = LocalSandboxConfig::default();
            let inputs = SandboxPolicyInputs {
                workspace_root: &work_dir,
                work_dir: &work_dir,
                writable_paths: std::slice::from_ref(&work_dir),
                denied_paths: &[],
                extra_read_paths: &[],
                network_allowed: false,
                read_only_rootfs: false,
                tmp_dir: None,
                cfg: &config,
            };
            run_confined_streaming(
                "sh",
                &["-c".to_owned(), "echo $$ > pid; exec sleep 30".to_owned()],
                &work_dir,
                &BTreeMap::new(),
                None,
                30,
                cancel,
                lines,
                &inputs,
            ).await
        });
        let pid = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                assert!(!task.is_finished(), "fixture process exited before cancellation");
                if let Ok(text) = tokio::fs::read_to_string(&pid_file).await
                    && let Ok(pid) = text.trim().parse::<u32>()
                {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let proc_entry = PathBuf::from(format!("/proc/{pid}"));
        assert!(proc_entry.exists());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(3), async {
            while proc_entry.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
    }
}
