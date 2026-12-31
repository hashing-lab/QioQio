use super::*;

fn trim_trailing_incomplete_utf8(buf: &mut Vec<u8>) {
    let len = buf.len();
    let mut cont_count = 0usize;
    while cont_count < 3 && cont_count < len && (buf[len - 1 - cont_count] & 0xC0) == 0x80 {
        cont_count += 1;
    }
    if cont_count == len {
        return;
    }
    let lead_idx = len - 1 - cont_count;
    let lead = buf[lead_idx];
    let expected_len = match lead {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return,
    };
    let tail = &buf[lead_idx..];
    if tail.len() >= expected_len {
        return;
    }
    if let Some(&b1) = tail.get(1) {
        let valid_b1 = match lead {
            0xE0 => (0xA0..=0xBF).contains(&b1),
            0xED => (0x80..=0x9F).contains(&b1),
            0xF0 => (0x90..=0xBF).contains(&b1),
            0xF4 => (0x80..=0x8F).contains(&b1),
            _ => (0x80..=0xBF).contains(&b1),
        };
        if !valid_b1 {
            return;
        }
    }
    buf.truncate(lead_idx);
}

async fn drain_bounded_stream<R>(
    mut reader: R,
    capture_cap: usize,
) -> std::io::Result<(Vec<u8>, bool)>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 8192];

    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if buf.len() < capture_cap {
            let remaining = capture_cap - buf.len();
            let take = remaining.min(n);
            buf.extend_from_slice(&chunk[..take]);
            if take < n {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }

    if truncated {
        trim_trailing_incomplete_utf8(&mut buf);
    }

    Ok((buf, truncated))
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn truncate_combined_utf8(
    raw_stdout: Vec<u8>,
    stdout_stream_truncated: bool,
    raw_stderr: Vec<u8>,
    stderr_stream_truncated: bool,
    max_output_bytes: Option<usize>,
) -> (String, String, bool) {
    let mut stdout = String::from_utf8_lossy(&raw_stdout).into_owned();
    let mut stderr = String::from_utf8_lossy(&raw_stderr).into_owned();
    let mut truncated = stdout_stream_truncated || stderr_stream_truncated;

    if let Some(limit) = max_output_bytes
        && stdout.len() + stderr.len() > limit
    {
        truncated = true;
        let stdout_keep = floor_char_boundary(&stdout, limit);
        stdout.truncate(stdout_keep);
        let remaining = limit.saturating_sub(stdout.len());
        let stderr_keep = floor_char_boundary(&stderr, remaining);
        stderr.truncate(stderr_keep);
    }

    (stdout, stderr, truncated)
}

async fn collect_reader_task(
    mut handle: tokio::task::JoinHandle<std::io::Result<(Vec<u8>, bool)>>,
    grace_on_timeout: bool,
) -> (Vec<u8>, bool) {
    if grace_on_timeout {
        match tokio::time::timeout(Duration::from_millis(DRAIN_GRACE_MS), &mut handle).await {
            Ok(Ok(Ok(res))) => res,
            Ok(_) => (Vec::new(), false),
            Err(_) => {
                handle.abort();
                (Vec::new(), true)
            }
        }
    } else {
        match handle.await {
            Ok(Ok(res)) => res,
            _ => (Vec::new(), false),
        }
    }
}

#[cfg(unix)]
struct LocalPgidGuard(Option<u32>);

#[cfg(unix)]
impl LocalPgidGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }

    fn kill_now(&mut self) {
        if let Some(pid) = self.0.take() {
            let _ = std::process::Command::new("kill")
                .args(["-9", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[cfg(unix)]
impl Drop for LocalPgidGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

pub(crate) async fn run_command_with_limits(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    stdin_data: Option<&str>,
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
) -> CoreResult<ExecOutput> {
    let started = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env_map)
        .kill_on_drop(true)
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!("program '{program}' not found"))
        } else {
            CoreError::Io(err)
        }
    })?;
    #[cfg(unix)]
    let mut pgid_guard = LocalPgidGuard(child.id());

    if let Some(input) = stdin_data
        && let Some(mut child_stdin) = child.stdin.take()
    {
        let payload = input.as_bytes().to_vec();
        tokio::spawn(async move {
            let _ = child_stdin.write_all(&payload).await;
            let _ = child_stdin.shutdown().await;
        });
    }

    let capture_cap = max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let stdout_reader = child
        .stdout
        .take()
        .map(|out| tokio::spawn(drain_bounded_stream(out, capture_cap)));
    let stderr_reader = child
        .stderr
        .take()
        .map(|err| tokio::spawn(drain_bounded_stream(err, capture_cap)));

    let (exit_code, timed_out) = match timeout_ms {
        Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), child.wait()).await {
            Ok(wait_res) => {
                #[cfg(unix)]
                pgid_guard.disarm();
                let status = wait_res?;
                (status.code().unwrap_or(-1), false)
            }
            Err(_) => {
                #[cfg(unix)]
                pgid_guard.kill_now();
                let _ = child.kill().await;
                let _ = child.wait().await;
                (-1, true)
            }
        },
        None => {
            let status = child.wait().await?;
            #[cfg(unix)]
            pgid_guard.disarm();
            (status.code().unwrap_or(-1), false)
        }
    };

    let (raw_stdout, stdout_trunc) = match stdout_reader {
        Some(h) => collect_reader_task(h, timed_out).await,
        None => (Vec::new(), false),
    };
    let (raw_stderr, stderr_trunc) = match stderr_reader {
        Some(h) => collect_reader_task(h, timed_out).await,
        None => (Vec::new(), false),
    };

    let (stdout, stderr, truncated) = truncate_combined_utf8(
        raw_stdout,
        stdout_trunc,
        raw_stderr,
        stderr_trunc,
        max_output_bytes,
    );

    Ok(ExecOutput {
        exit_code,
        stdout,
        stderr,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        timed_out,
        truncated,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn run_command_with_limits_reaps_grandchild_process_group_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let env = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
        let out = run_command_with_limits(
            "sh",
            &[
                "-c".to_owned(),
                format!("sleep 30 & echo $! > '{}'; wait", pid_file.display()),
            ],
            dir.path(),
            &env,
            None,
            Some(200),
            Some(4096),
        )
        .await
        .unwrap();
        assert!(out.timed_out);
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .is_ok_and(|s| s.success());
            assert!(!alive, "grandchild pid {pid} survived local exec timeout");
        }
    }
}
