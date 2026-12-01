use super::*;

// ============================================================================
// Interactive E2E Drivers & Opaque-Box Assertions (`qioqio-harness chat`)
// ============================================================================

fn spawn_chunked_reader<R: Read + Send + 'static>(
    mut reader: R,
    buf: Arc<Mutex<String>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let text = String::from_utf8_lossy(&chunk[..n]);
                    if let Ok(mut guard) = buf.lock() {
                        guard.push_str(&text);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    })
}

/// Streaming piped driver for `qioqio-harness chat --ui plain`.
/// Uses chunked raw byte readers (not `read_line`) so prompts without trailing
/// newlines (like `Approve tool execution? [y/N]: `) are observable immediately.
pub struct ChatPipedDriver {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout_buf: Arc<Mutex<String>>,
    stderr_buf: Arc<Mutex<String>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    work_dir: PathBuf,
    pid: u32,
}

impl ChatPipedDriver {
    pub fn wait_for_file(&self, rel_path: &str, timeout: Duration) -> PathBuf {
        let target = self.work_dir.join(rel_path);
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if target.exists() {
                return target;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "timed out after {timeout:?} waiting for file '{}'\nstdout:\n{}\nstderr:\n{}",
            target.display(),
            self.stdout_snapshot(),
            self.stderr_snapshot()
        );
    }

    pub fn stdout_len(&self) -> usize {
        self.stdout_buf.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn stdout_snapshot(&self) -> String {
        self.stdout_buf
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn stderr_snapshot(&self) -> String {
        self.stderr_buf
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn wait_for_stdout_contains(&self, substr: &str, timeout: Duration) {
        let _ = self.wait_for_stdout_contains_from(0, substr, timeout);
    }

    pub fn wait_for_stdout_contains_from(
        &self,
        from_byte: usize,
        substr: &str,
        timeout: Duration,
    ) -> usize {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(guard) = self.stdout_buf.lock() {
                let start = from_byte.min(guard.len());
                if let Some(rel_idx) = guard[start..].find(substr) {
                    return start + rel_idx + substr.len();
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "timed out after {timeout:?} waiting for stdout (from offset {from_byte}) to contain '{substr}'\nstdout:\n{}\nstderr:\n{}",
            self.stdout_snapshot(),
            self.stderr_snapshot()
        );
    }

    pub fn wait_for_stderr_contains(&self, substr: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(guard) = self.stderr_buf.lock()
                && guard.contains(substr)
            {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "timed out after {timeout:?} waiting for stderr to contain '{substr}'\nstdout:\n{}\nstderr:\n{}",
            self.stdout_snapshot(),
            self.stderr_snapshot()
        );
    }

    pub fn send_line(&mut self, line: &str) {
        let stdin = self
            .stdin
            .as_mut()
            .expect("stdin already closed before send_line");
        writeln!(stdin, "{line}").expect("write line to piped stdin");
        stdin.flush().expect("flush piped stdin");
    }

    pub fn send_raw(&mut self, bytes: &[u8]) {
        let stdin = self
            .stdin
            .as_mut()
            .expect("stdin already closed before send_raw");
        stdin
            .write_all(bytes)
            .expect("write raw bytes to piped stdin");
        stdin.flush().expect("flush piped stdin");
    }

    pub fn close_stdin(&mut self) {
        self.stdin.take();
    }

    pub fn send_sigint(&self) {
        let pid_str = self.pid.to_string();
        let status = Command::new("/bin/kill")
            .args(["-INT", &pid_str])
            .status()
            .expect("invoke /bin/kill -INT");
        assert!(
            status.success(),
            "/bin/kill -INT {pid_str} failed with {status:?}"
        );
    }

    pub fn wait_with_timeout(&mut self, timeout: Duration) -> CmdOutput {
        let mut child = self.child.take().expect("child already waited");
        let deadline = Instant::now() + timeout;
        let exit_status = loop {
            match child.try_wait().expect("poll child status") {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    self.stdin.take();
                    if let Some(h) = self.stdout_thread.take() {
                        let _ = h.join();
                    }
                    if let Some(h) = self.stderr_thread.take() {
                        let _ = h.join();
                    }
                    panic!(
                        "piped child pid={} timed out after {timeout:?}\nstdout:\n{}\nstderr:\n{}",
                        self.pid,
                        self.stdout_snapshot(),
                        self.stderr_snapshot()
                    );
                }
                None => thread::sleep(Duration::from_millis(20)),
            }
        };

        self.stdin.take();
        if let Some(h) = self.stdout_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }

        CmdOutput {
            status_code: exit_status.code().unwrap_or(-1),
            success: exit_status.success(),
            stdout: self.stdout_snapshot(),
            stderr: self.stderr_snapshot(),
        }
    }
}

impl Drop for ChatPipedDriver {
    fn drop(&mut self) {
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(h) = self.stdout_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }
    }
}

impl HarnessCmd {
    pub fn spawn_piped(mut self, work_dir: &Path) -> ChatPipedDriver {
        self.cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = self.cmd.spawn().expect("spawn piped qioqio-harness");
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        let stdout_buf = Arc::new(Mutex::new(String::new()));
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stdout_thread = Some(spawn_chunked_reader(stdout, Arc::clone(&stdout_buf)));
        let stderr_thread = Some(spawn_chunked_reader(stderr, Arc::clone(&stderr_buf)));

        ChatPipedDriver {
            child: Some(child),
            stdin,
            stdout_buf,
            stderr_buf,
            stdout_thread,
            stderr_thread,
            work_dir: work_dir.to_path_buf(),
            pid,
        }
    }

    pub fn run_in_pty(
        &self,
        cols: u16,
        rows: u16,
        steps: &[PtyStep],
        overall_timeout: Duration,
    ) -> PtyOutcome {
        let bin = self.cmd.get_program().to_string_lossy().into_owned();
        let args: Vec<String> = self
            .cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let cwd = self
            .cmd
            .get_current_dir()
            .map(|p| p.to_string_lossy().into_owned());

        let mut env_set = serde_json::Map::new();
        let mut env_remove = Vec::new();
        for (k, v) in self.cmd.get_envs() {
            let key = k.to_string_lossy().into_owned();
            match v {
                Some(val) => {
                    env_set.insert(key, Value::String(val.to_string_lossy().into_owned()));
                }
                None => {
                    env_remove.push(key);
                }
            }
        }

        let steps_json: Vec<Value> = steps
            .iter()
            .map(|step| match step {
                PtyStep::SleepMs(ms) => json!({ "kind": "sleep_ms", "ms": ms }),
                PtyStep::SendBytes(bytes) => json!({ "kind": "send_bytes", "bytes": bytes }),
                PtyStep::SendLineCr(line) => {
                    let mut b = line.as_bytes().to_vec();
                    b.push(b'\r');
                    json!({ "kind": "send_bytes", "bytes": b })
                }
                PtyStep::WaitForFile { path, timeout_ms } => json!({
                    "kind": "wait_for_file",
                    "path": path.to_string_lossy(),
                    "timeout_ms": timeout_ms,
                }),
                PtyStep::WriteFile { path, content } => json!({
                    "kind": "write_file",
                    "path": path.to_string_lossy(),
                    "content": content,
                }),
                PtyStep::WaitForFileContains {
                    path,
                    substr,
                    min_count,
                    timeout_ms,
                } => json!({
                    "kind": "wait_for_file_contains",
                    "path": path.to_string_lossy(),
                    "substr": substr,
                    "min_count": min_count,
                    "timeout_ms": timeout_ms,
                }),
                PtyStep::WaitForPtyContains { substr, timeout_ms } => json!({
                    "kind": "wait_for_pty_contains",
                    "substr": substr,
                    "timeout_ms": timeout_ms,
                }),
                PtyStep::WaitForPtyContainsAfter {
                    anchor,
                    substr,
                    timeout_ms,
                } => json!({
                    "kind": "wait_for_pty_contains_after",
                    "anchor": anchor,
                    "substr": substr,
                    "timeout_ms": timeout_ms,
                }),
                PtyStep::WaitForRawPtyContains { substr, timeout_ms } => json!({
                    "kind": "wait_for_raw_pty_contains",
                    "substr": substr,
                    "timeout_ms": timeout_ms,
                }),
                PtyStep::Resize { cols, rows } => json!({
                    "kind": "resize",
                    "cols": cols,
                    "rows": rows,
                }),
                PtyStep::SendSigint => json!({ "kind": "send_sigint" }),
            })
            .collect();

        let payload = json!({
            "bin": bin,
            "args": args,
            "cwd": cwd,
            "env_set": env_set,
            "env_remove": env_remove,
            "cols": cols,
            "rows": rows,
            "timeout_secs": overall_timeout.as_secs_f64(),
            "steps": steps_json,
        });

        let py_script = r#"
import base64, errno, fcntl, json, os, pty, re, select, signal, struct, subprocess, sys, termios, time

cfg = json.loads(sys.stdin.read())
ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-_]")

master_fd, slave_fd = pty.openpty()
def set_winsize(fd, cols, rows):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

set_winsize(slave_fd, cfg["cols"], cfg["rows"])
set_winsize(master_fd, cfg["cols"], cfg["rows"])

child_env = dict(os.environ)
for k in cfg["env_remove"]:
    child_env.pop(k, None)
for k, v in cfg["env_set"].items():
    child_env[k] = v
child_env.setdefault("TERM", "xterm-256color")

def preexec():
    os.setsid()
    fcntl.ioctl(slave_fd, termios.TIOCSCTTY, 0)

proc = subprocess.Popen(
    [cfg["bin"], *cfg["args"]],
    stdin=slave_fd,
    stdout=slave_fd,
    stderr=slave_fd,
    cwd=cfg["cwd"],
    env=child_env,
    preexec_fn=preexec,
    close_fds=True,
)
os.set_blocking(master_fd, False)

raw_buf = bytearray()
dsr_checked_up_to = 0
deadline = time.monotonic() + cfg["timeout_secs"]

def drain_once(wait_s):
    global dsr_checked_up_to
    r, _, _ = select.select([master_fd], [], [], wait_s)
    if master_fd in r:
        while True:
            try:
                chunk = os.read(master_fd, 65536)
            except BlockingIOError:
                break
            except OSError as e:
                if e.errno in (errno.EAGAIN, errno.EWOULDBLOCK, errno.EIO):
                    break
                raise
            if not chunk:
                break
            raw_buf.extend(chunk)
        while True:
            idx = raw_buf.find(b"\x1b[6n", dsr_checked_up_to)
            if idx == -1:
                dsr_checked_up_to = max(0, len(raw_buf) - 4)
                break
            try:
                os.write(master_fd, b"\x1b[1;1R")
            except OSError:
                pass
            dsr_checked_up_to = idx + 4

def fail_with(msg):
    try:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=2)
    except Exception:
        pass
    drain_once(0.05)
    sys.stderr.write(msg + "\nPTY stripped:\n" + ANSI_RE.sub("", raw_buf.decode("utf-8", errors="replace")))
    sys.exit(1)

for step in cfg["steps"]:
    if time.monotonic() > deadline:
        fail_with(f"PTY overall timeout before step {step}")
    kind = step["kind"]
    if kind == "sleep_ms":
        end_t = min(deadline, time.monotonic() + step["ms"] / 1000.0)
        while time.monotonic() < end_t:
            drain_once(min(0.02, max(0.001, end_t - time.monotonic())))
    elif kind == "send_bytes":
        data = bytes(step["bytes"])
        pos = 0
        while pos < len(data):
            written = os.write(master_fd, data[pos:])
            pos += written
        drain_once(0.01)
    elif kind == "wait_for_file":
        step_end = min(deadline, time.monotonic() + step["timeout_ms"] / 1000.0)
        p = step["path"]
        while not os.path.exists(p):
            if time.monotonic() >= step_end:
                fail_with(f"timeout waiting for file {p}")
            if proc.poll() is not None and not os.path.exists(p):
                drain_once(0.05)
                if not os.path.exists(p):
                    fail_with(f"process exited rc={proc.returncode} before file {p} appeared")
            drain_once(0.02)
    elif kind == "write_file":
        p = step["path"]
        parent = os.path.dirname(p)
        if parent:
            os.makedirs(parent, exist_ok=True)
        with open(p, "w", encoding="utf-8") as f:
            f.write(step["content"])
        drain_once(0.01)
    elif kind == "wait_for_file_contains":
        step_end = min(deadline, time.monotonic() + step["timeout_ms"] / 1000.0)
        p = step["path"]
        sub = step["substr"]
        min_cnt = step["min_count"]
        def file_ok():
            if not os.path.exists(p):
                return False
            with open(p, "r", encoding="utf-8", errors="replace") as f:
                return f.read().count(sub) >= min_cnt
        while not file_ok():
            if time.monotonic() >= step_end:
                fail_with(f"timeout waiting for {p} to contain '{sub}' >= {min_cnt} times")
            if proc.poll() is not None and not file_ok():
                drain_once(0.05)
                if not file_ok():
                    fail_with(f"process exited rc={proc.returncode} before {p} contained '{sub}' x{min_cnt}")
            drain_once(0.02)
    elif kind == "wait_for_pty_contains":
        step_end = min(deadline, time.monotonic() + step["timeout_ms"] / 1000.0)
        sub = step["substr"]
        def pty_ok():
            stripped = ANSI_RE.sub("", raw_buf.decode("utf-8", errors="replace"))
            return sub in stripped
        while not pty_ok():
            if time.monotonic() >= step_end:
                fail_with(f"timeout waiting for PTY output to contain '{sub}'")
            if proc.poll() is not None:
                drain_once(0.05)
                if pty_ok():
                    break
                fail_with(f"process exited rc={proc.returncode} before PTY contained '{sub}'")
            drain_once(0.02)
    elif kind == "wait_for_pty_contains_after":
        step_end = min(deadline, time.monotonic() + step["timeout_ms"] / 1000.0)
        anchor = step["anchor"]
        sub = step["substr"]
        def pty_after_ok():
            stripped = ANSI_RE.sub("", raw_buf.decode("utf-8", errors="replace"))
            idx = stripped.find(anchor)
            return idx != -1 and sub in stripped[idx + len(anchor):]
        while not pty_after_ok():
            if time.monotonic() >= step_end:
                fail_with(f"timeout waiting for PTY output to contain '{sub}' after '{anchor}'")
            if proc.poll() is not None:
                drain_once(0.05)
                if pty_after_ok():
                    break
                fail_with(f"process exited rc={proc.returncode} before PTY contained '{sub}' after '{anchor}'")
            drain_once(0.02)
    elif kind == "wait_for_raw_pty_contains":
        step_end = min(deadline, time.monotonic() + step["timeout_ms"] / 1000.0)
        sub_bytes = step["substr"].encode("utf-8")
        def raw_pty_ok():
            return sub_bytes in raw_buf
        while not raw_pty_ok():
            if time.monotonic() >= step_end:
                fail_with(f"timeout waiting for raw PTY output to contain {step['substr']!r}")
            if proc.poll() is not None:
                drain_once(0.05)
                if raw_pty_ok():
                    break
                fail_with(f"process exited rc={proc.returncode} before raw PTY contained {step['substr']!r}")
            drain_once(0.02)
    elif kind == "resize":
        set_winsize(slave_fd, step["cols"], step["rows"])
        set_winsize(master_fd, step["cols"], step["rows"])
        try:
            os.kill(proc.pid, signal.SIGWINCH)
        except ProcessLookupError:
            pass
        drain_once(0.03)
    elif kind == "send_sigint":
        try:
            os.kill(proc.pid, signal.SIGINT)
        except ProcessLookupError:
            pass
        drain_once(0.02)

while proc.poll() is None:
    if time.monotonic() >= deadline:
        fail_with("PTY timeout waiting for process exit after steps")
    drain_once(0.02)

for _ in range(5):
    drain_once(0.01)

attrs = termios.tcgetattr(slave_fd)
lflag = attrs[3]
cooked_restored = bool((lflag & termios.ICANON) and (lflag & termios.ECHO))
os.close(slave_fd)
os.close(master_fd)

print(json.dumps({
    "exit_code": proc.returncode,
    "raw_b64": base64.b64encode(bytes(raw_buf)).decode("ascii"),
    "cooked_restored": cooked_restored,
}))
"#;

        let mut child = Command::new("python3")
            .args(["-c", py_script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn python3 PTY driver");

        if let Some(mut stdin) = child.stdin.take() {
            let body = serde_json::to_vec(&payload).expect("serialize PTY payload");
            stdin.write_all(&body).expect("write PTY payload to python3");
        }

        let out = child
            .wait_with_output()
            .expect("wait for python3 PTY driver");
        assert!(
            out.status.success(),
            "PtyChatDriver failed (python rc={:?}):\nstderr:\n{}\nstdout:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );

        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from PtyChatDriver: {e}\nstdout:\n{}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        let status_code = parsed["exit_code"].as_i64().unwrap_or(-1) as i32;
        let raw_b64 = parsed["raw_b64"].as_str().unwrap_or("");
        let raw_bytes = decode_base64(raw_b64);
        let cooked_restored = parsed["cooked_restored"].as_bool().unwrap_or(false);

        PtyOutcome {
            status_code,
            raw_bytes,
            cooked_restored,
        }
    }
}
