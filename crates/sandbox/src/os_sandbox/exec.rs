use super::*;

use super::policy::{PreparedPolicy, build_policy_and_pins, map_sandbox_error};
use super::utf8::truncate_combined_utf8;
#[cfg(target_os = "linux")]
use super::linux_bwrap;

const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 3600;

pub(crate) fn prepare_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
) -> SandboxCommand {
    let mut cmd = SandboxCommand::new(program).args(args.to_vec()).cwd(cwd);
    for (k, v) in env_map {
        cmd = cmd.env(k.clone(), v.clone());
    }
    cmd
}

#[cfg(target_os = "linux")]
struct PgidKillGuard(Option<u32>);

#[cfg(target_os = "linux")]
impl PgidKillGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }

    fn kill_now(&mut self) {
        if let Some(pid) = self.0.take() {
            let _ = std::process::Command::new("kill")
                .args(["-9", &format!("-{pid}")])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for PgidKillGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
async fn run_bwrap_exec(
    bwrap_prog: &str,
    bwrap_args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    stdin_data: Option<&str>,
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
) -> CoreResult<ExecOutput> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let started = Instant::now();
    let mut cmd = tokio::process::Command::new(bwrap_prog);
    cmd.args(bwrap_args)
        .current_dir(cwd)
        .env_clear()
        .envs(env_map)
        .kill_on_drop(true)
        .process_group(0)
        .stdin(if stdin_data.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = cmd.spawn().map_err(CoreError::Io)?;
    let mut pgid_guard = PgidKillGuard(child.id());
    let stdin_writer = stdin_data.and_then(|_| child.stdin.take());

    let cap = max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let read_cap = if max_output_bytes.is_some() {
        cap.saturating_add(8)
    } else {
        cap
    };
    let timeout = timeout_ms
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_EXEC_TIMEOUT_SECS));

    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");

    let wait_res = tokio::time::timeout(timeout, async {
        let in_fut = async {
            if let (Some(input), Some(mut writer)) = (stdin_data, stdin_writer) {
                let _ = writer.write_all(input.as_bytes()).await;
                let _ = writer.shutdown().await;
            }
        };
        let out_fut = async {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut trunc = false;
            while let Ok(n) = stdout_pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let room = read_cap.saturating_sub(buf.len());
                if room > 0 {
                    let take = room.min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        trunc = true;
                    }
                } else {
                    trunc = true;
                }
            }
            (buf, trunc)
        };
        let err_fut = async {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut trunc = false;
            while let Ok(n) = stderr_pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let room = read_cap.saturating_sub(buf.len());
                if room > 0 {
                    let take = room.min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        trunc = true;
                    }
                } else {
                    trunc = true;
                }
            }
            (buf, trunc)
        };
        let (_, status_res, out_res, err_res) =
            tokio::join!(in_fut, child.wait(), out_fut, err_fut);
        (status_res, out_res, err_res)
    })
    .await;

    match wait_res {
        Ok((status_res, (raw_out, out_trunc), (raw_err, err_trunc))) => {
            pgid_guard.disarm();
            let status = status_res.map_err(CoreError::Io)?;
            let (stdout, stderr, truncated) =
                truncate_combined_utf8(raw_out, raw_err, out_trunc || err_trunc, max_output_bytes);
            Ok(ExecOutput {
                exit_code: status.code().unwrap_or(-1),
                stdout,
                stderr,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                timed_out: false,
                truncated,
            })
        }
        Err(_) => {
            pgid_guard.kill_now();
            let _ = child.start_kill();
            let _ = child.wait().await;
            Ok(ExecOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: "command timed out".to_owned(),
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                timed_out: true,
                truncated: false,
            })
        }
    }
}

pub(crate) fn prepare_env_with_tmp(
    base_env: &BTreeMap<String, String>,
    tmp_dir: &Path,
    proxy: Option<&ScopedNetProxy>,
) -> BTreeMap<String, String> {
    let mut env = base_env.clone();
    for key in ["PATH", "LANG", "LC_ALL", "TERM"] {
        if !env.contains_key(key)
            && let Ok(val) = std::env::var(key)
        {
            env.insert(key.to_owned(), val);
        }
    }
    let tmp_str = tmp_dir.to_string_lossy().into_owned();
    for k in ["TMPDIR", "TEMP", "TMP"] {
        env.entry(k.to_owned()).or_insert_with(|| tmp_str.clone());
    }
    if let Some(p) = proxy {
        env.extend(p.env_vars());
    }
    env
}

pub async fn maybe_start_scoped_proxy(
    network_allowed: bool,
    cfg: &LocalSandboxConfig,
) -> CoreResult<Option<ScopedNetProxy>> {
    if !network_allowed {
        return Ok(None);
    }
    match &cfg.network_mode {
        OsNetworkMode::ScopedWhitelist {
            allowed_domains,
            allowed_cidrs,
        } => {
            if cfg.fail_closed && allowed_domains.is_empty() && allowed_cidrs.is_empty() {
                return Err(CoreError::SafetyViolation(
                    "fail-closed requires allowed_domains or allowed_cidrs for scoped_whitelist"
                        .to_owned(),
                ));
            }
            let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
                allowed_domains: allowed_domains.clone(),
                allowed_cidrs: allowed_cidrs.clone(),
                allow_all: false,
            })
            .await?;
            Ok(Some(proxy))
        }
        OsNetworkMode::Offline => Ok(None),
        OsNetworkMode::Unrestricted => {
            if cfg.fail_closed {
                return Err(CoreError::SafetyViolation(
                    "fail-closed forbids network_mode = 'unrestricted'".to_owned(),
                ));
            }
            // Monitor-only proxy: outbound traffic is allowed, but cloud metadata
            // IPs/hosts stay hard-blocked (guard posture, HITL bypass via interception).
            let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
                allowed_domains: Vec::new(),
                allowed_cidrs: Vec::new(),
                allow_all: true,
            })
            .await?;
            Ok(Some(proxy))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_sandboxed_exec(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    stdin_data: Option<&str>,
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
    inputs: &SandboxPolicyInputs<'_>,
    existing_proxy: Option<&ScopedNetProxy>,
) -> CoreResult<ExecOutput> {
    let owned_tmp = if inputs.tmp_dir.is_none() {
        Some(ScopedSandboxTempDir::create()?)
    } else {
        None
    };
    let tmp_path = inputs
        .tmp_dir
        .or_else(|| owned_tmp.as_ref().map(ScopedSandboxTempDir::path))
        .expect("tmp_dir resolved");

    let owned_proxy = if existing_proxy.is_none() {
        maybe_start_scoped_proxy(inputs.network_allowed, inputs.cfg).await?
    } else {
        None
    };
    let active_proxy = existing_proxy.or(owned_proxy.as_ref());
    let eff_env = prepare_env_with_tmp(env_map, tmp_path, active_proxy);

    let sandbox = Sandbox::new(ResourceAuthority::new(ResourceProfile::Expanded));
    let mut eff_inputs = inputs.clone();
    eff_inputs.tmp_dir = Some(tmp_path);
    let PreparedPolicy {
        policy,
        pins,
        read_roots,
        write_roots,
    } = build_policy_and_pins(&sandbox, &eff_inputs, &eff_env)?;

    #[cfg(target_os = "linux")]
    {
        // Denylist-only `guard` shape first: writable host root with read-only re-binds
        // over the deny-write blacklist (no allowlist enumeration anywhere), plus the
        // workspace-scoped credential read shadow (`base64 .env` stays redacted).
        let offline = !inputs.network_allowed
            || matches!(inputs.cfg.network_mode, OsNetworkMode::Offline);
        let strict_scoped_whitelist = inputs.cfg.fail_closed
            && inputs.network_allowed
            && matches!(inputs.cfg.network_mode, OsNetworkMode::ScopedWhitelist { .. });
        if inputs.cfg.deny_write_only {
            let shadowed = linux_bwrap::collect_denied_files(
                &[inputs.workspace_root.to_path_buf()],
                &crate::toolchain_caches::guard_read_shadow_patterns(),
            );
            if let Some((bwrap_prog, bwrap_args)) = linux_bwrap::wrap_guard_denywrite(
                program,
                args,
                cwd,
                inputs.denied_paths,
                &shadowed,
                offline,
            ) {
                return run_bwrap_exec(
                    &bwrap_prog,
                    &bwrap_args,
                    cwd,
                    &eff_env,
                    stdin_data,
                    timeout_ms,
                    max_output_bytes,
                )
                .await;
            }
        }
        let mut scan_roots = read_roots.clone();
        for w in &write_roots {
            if !scan_roots.contains(w) {
                scan_roots.push(w.clone());
            }
        }
        // Two bubblewrap shapes (see `wrap_with_bwrap`):
        // * strict (`fail_closed`): whitelist namespace — unlisted paths are invisible.
        // * permissive (legacy ws shape; non-guard): read-only host root + writable grants, so
        //   reads are unrestricted while writes stay confined and credential files are
        //   shadowed from shell pipelines. Falls back to plain Landlock (with a
        //   read-everywhere grant, see `build_policy_and_pins`) when bwrap is absent.
        {
            let permissive = !inputs.cfg.fail_closed;
            let denied_files = linux_bwrap::collect_denied_files(&scan_roots, inputs.denied_paths);
            if !strict_scoped_whitelist
                && (permissive || !denied_files.is_empty())
                && let Some((bwrap_prog, bwrap_args)) = linux_bwrap::wrap_with_bwrap(
                    program,
                    args,
                    cwd,
                    &read_roots,
                    &write_roots,
                    &denied_files,
                    offline,
                    permissive,
                )
            {
                return run_bwrap_exec(
                    &bwrap_prog,
                    &bwrap_args,
                    cwd,
                    &eff_env,
                    stdin_data,
                    timeout_ms,
                    max_output_bytes,
                )
                .await;
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (&read_roots, &write_roots);

    let cmd = prepare_command(program, args, cwd, &eff_env);
    let fail_closed = inputs.cfg.fail_closed;
    let prog_owned = program.to_owned();
    let stdin_owned = stdin_data.map(str::to_owned);
    let cap = max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let read_cap = if max_output_bytes.is_some() {
        cap.saturating_add(8)
    } else {
        cap
    };
    let timeout = timeout_ms
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_EXEC_TIMEOUT_SECS));

    let (_lifetime, mut owner) = tokio::sync::oneshot::channel::<()>();
    let started = Instant::now();
    let (raw_out, raw_err, out_trunc, err_trunc, exit_code, timed_out) =
        tokio::task::spawn_blocking(move || -> CoreResult<_> {
            use std::io::Read as _;

            let _pins = pins;
            let mut child = if stdin_owned.is_some() {
                sandbox.spawn_piped(&policy, cmd)
            } else {
                sandbox.spawn(&policy, cmd)
            }
            .map_err(|e| map_sandbox_error(e, fail_closed, &prog_owned))?;

            if let Some(input) = stdin_owned
                && let Some(mut stdin_writer) = child.take_stdin()
            {
                std::thread::spawn(move || {
                    let _ = stdin_writer.write_all(input.as_bytes());
                    let _ = stdin_writer.flush();
                    drop(stdin_writer);
                });
            }

            let spawn_capped_reader = |reader: Option<Box<dyn std::io::Read + Send>>| {
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut trunc = false;
                    if let Some(mut r) = reader {
                        let mut chunk = [0u8; 4096];
                        loop {
                            match r.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    let room = read_cap.saturating_sub(buf.len());
                                    if room > 0 {
                                        let take = room.min(n);
                                        buf.extend_from_slice(&chunk[..take]);
                                        if take < n {
                                            trunc = true;
                                        }
                                    } else {
                                        trunc = true;
                                    }
                                }
                            }
                        }
                    }
                    (buf, trunc)
                })
            };
            let out_thread =
                spawn_capped_reader(child.take_stdout().map(|r| Box::new(r) as Box<dyn std::io::Read + Send>));
            let err_thread =
                spawn_capped_reader(child.take_stderr().map(|r| Box::new(r) as Box<dyn std::io::Read + Send>));

            let mut timed_out = false;
            let mut cancelled = false;
            loop {
                if !matches!(
                    owner.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                ) {
                    cancelled = true;
                    let _ = child.terminate_tree_bounded(Duration::from_millis(500));
                    break;
                }
                if started.elapsed() >= timeout {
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

            if cancelled {
                return Err(CoreError::Cancelled);
            }

            let exit_code = if timed_out {
                -1
            } else {
                child
                    .wait_with_output(Duration::from_millis(500))
                    .ok()
                    .and_then(|o| o.status)
                    .and_then(|s| s.code())
                    .unwrap_or(-1)
            };

            if timed_out {
                let drain_until = Instant::now() + Duration::from_millis(50);
                while (!out_thread.is_finished() || !err_thread.is_finished())
                    && Instant::now() < drain_until
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let (raw_out, out_trunc) = if timed_out && !out_thread.is_finished() {
                (Vec::new(), false)
            } else {
                out_thread.join().unwrap_or_default()
            };
            let (raw_err, err_trunc) = if timed_out && !err_thread.is_finished() {
                (Vec::new(), false)
            } else {
                err_thread.join().unwrap_or_default()
            };
            Ok((raw_out, raw_err, out_trunc, err_trunc, exit_code, timed_out))
        })
        .await
        .map_err(|e| CoreError::Sandbox(format!("sandboxed exec task failed: {e}")))??;

    let (stdout, stderr, truncated) =
        truncate_combined_utf8(raw_out, raw_err, out_trunc || err_trunc, max_output_bytes);

    Ok(ExecOutput {
        exit_code,
        stdout,
        stderr,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        timed_out,
        truncated,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod cancel_tests {
    use super::*;

    #[test]
    fn dropping_run_sandboxed_exec_reaps_child_and_unblocks_runtime_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let work_dir = tmp.path().to_path_buf();
        let pid_file = work_dir.join("child.pid");

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let pid_opt = rt.block_on(async {
            let wd = work_dir.clone();
            let pf = pid_file.clone();
            let task = tokio::spawn(async move {
                let cfg = LocalSandboxConfig {
                    fail_closed: false,
                    network_mode: OsNetworkMode::Offline,
                    force_unsupported_for_test: false,
                    deny_write_only: false,
                };
                let inputs = SandboxPolicyInputs {
                    workspace_root: &wd,
                    work_dir: &wd,
                    writable_paths: std::slice::from_ref(&wd),
                    denied_paths: &[],
                    extra_read_paths: &[],
                    network_allowed: false,
                    read_only_rootfs: false,
                    tmp_dir: None,
                    cfg: &cfg,
                };
                let cmd = format!("echo $$ > '{}'; exec sleep 30", pf.display());
                run_sandboxed_exec(
                    "sh",
                    &["-c".to_owned(), cmd],
                    &wd,
                    &BTreeMap::new(),
                    None,
                    Some(30_000),
                    Some(8192),
                    &inputs,
                    None,
                )
                .await
            });

            let pid = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Ok(text) = tokio::fs::read_to_string(&pid_file).await
                        && let Ok(pid) = text.trim().parse::<u32>()
                    {
                        break Some(pid);
                    }
                    if task.is_finished() {
                        break None;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap_or(None);

            task.abort();
            let _ = task.await;
            pid
        });

        // Runtime drop MUST complete rapidly (well under the 30s child sleep), proving no
        // spawn_blocking worker remains wedged after cancellation.
        let drop_start = Instant::now();
        drop(rt);
        assert!(
            drop_start.elapsed() < Duration::from_secs(4),
            "tokio Runtime::drop blocked for {:?} after cancelling run_sandboxed_exec",
            drop_start.elapsed()
        );

        if let Some(pid) = pid_opt {
            let proc_entry = PathBuf::from(format!("/proc/{pid}"));
            let deadline = Instant::now() + Duration::from_secs(2);
            while proc_entry.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                !proc_entry.exists(),
                "cancelled sandboxed child pid {pid} leaked after drop"
            );
        }
    }

    #[tokio::test]
    async fn bwrap_large_stdin_and_timeout_reap_process_group_without_deadlock() {
        let Some(bwrap) = super::linux_bwrap::probe_bwrap() else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let work_dir = tmp.path().to_path_buf();
        let pid_file = work_dir.join("grandchild.pid");
        let cmd_str = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let Some((prog, args)) = super::linux_bwrap::wrap_with_bwrap(
            "sh",
            &["-c".to_owned(), cmd_str],
            &work_dir,
            &[],
            std::slice::from_ref(&work_dir),
            &[],
            true,
            true,
        ) else {
            let _ = bwrap;
            return;
        };
        let large_stdin = "a".repeat(256 * 1024);
        let started = Instant::now();
        let out = run_bwrap_exec(
            &prog,
            &args,
            &work_dir,
            &BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]),
            Some(&large_stdin),
            Some(250),
            Some(4096),
        )
        .await
        .unwrap();
        assert!(out.timed_out, "expected bwrap timeout, got {out:?}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "large stdin deadlocked bwrap exec: {:?}",
            started.elapsed()
        );
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(
                !PathBuf::from(format!("/proc/{pid}")).exists(),
                "bwrap grandchild pid {pid} survived timeout"
            );
        }
    }
}
