use super::*;

pub fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("resolve workspace root from CARGO_MANIFEST_DIR")
        .to_path_buf()
}

pub fn mock_acp_agent_path() -> PathBuf {
    workspace_root().join("tests/fixtures/mock_acp_agent.py")
}

pub fn profiles_dir() -> PathBuf {
    workspace_root().join("profiles")
}

pub fn harness_bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qioqio-harness"))
}

pub fn cli_fixture_path(name: &str) -> PathBuf {
    workspace_root().join("crates/cli/tests/fixtures").join(name)
}

pub struct CmdOutput {
    pub status_code: i32,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn from_output(out: Output) -> Self {
        Self {
            status_code: out.status.code().unwrap_or(-1),
            success: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    pub fn parse_json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| {
            panic!(
                "expected valid JSON on stdout (exit={}), parse error: {e}\nstdout:\n{}\nstderr:\n{}",
                self.status_code, self.stdout, self.stderr
            )
        })
    }
}

/// Asserts a command exited non-zero AND emitted a non-empty diagnostic on stderr or stdout.
pub fn assert_failure_diagnostic(out: &CmdOutput, msg: &str) {
    assert!(
        !out.success,
        "{msg} (expected non-zero exit, got 0)\nstdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    assert!(
        !out.stderr.trim().is_empty() || !out.stdout.trim().is_empty(),
        "{msg}: failed without any diagnostic output on stderr or stdout (exit={})",
        out.status_code
    );
}

/// Offline-sanitized builder invoking `env!("CARGO_BIN_EXE_qioqio-harness")`.
pub struct HarnessCmd {
    pub(crate) cmd: Command,
}

impl HarnessCmd {
    pub fn new(test_dir: &TestDir) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
        sanitize_cmd_env(&mut cmd, test_dir);
        cmd.current_dir(test_dir.path());
        Self { cmd }
    }

    pub fn arg(mut self, arg: impl AsRef<std::ffi::OsStr>) -> Self {
        self.cmd.arg(arg);
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.cmd.args(args);
        self
    }

    pub fn env(mut self, k: &str, v: impl AsRef<std::ffi::OsStr>) -> Self {
        self.cmd.env(k, v);
        self
    }

    pub fn with_env(self, k: &str, v: impl AsRef<std::ffi::OsStr>) -> Self {
        self.env(k, v)
    }

    pub fn with_envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<std::ffi::OsStr>,
        V: AsRef<std::ffi::OsStr>,
    {
        for (k, v) in vars {
            self.cmd.env(k, v);
        }
        self
    }

    pub fn with_lang(self, lang: &str) -> Self {
        self.env("QIOQIO_LANG", lang)
    }

    pub fn allow_local_network(self) -> Self {
        self.env_remove("QIOQIO_OFFLINE")
    }

    pub fn prepend_path(mut self, dir: &Path) -> Self {
        let current_path = self
            .cmd
            .get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new("PATH"))
            .and_then(|(_, v)| v.map(std::ffi::OsStr::to_os_string))
            .or_else(|| env::var_os("PATH"));
        let mut paths = vec![dir.to_path_buf()];
        if let Some(existing) = current_path {
            paths.extend(env::split_paths(&existing));
        }
        let joined = env::join_paths(paths).expect("join PATH entries");
        self.cmd.env("PATH", joined);
        self
    }

    pub fn env_remove(mut self, k: &str) -> Self {
        self.cmd.env_remove(k);
        self
    }

    pub fn current_dir(mut self, dir: &Path) -> Self {
        self.cmd.current_dir(dir);
        self
    }

    pub fn run(mut self) -> CmdOutput {
        let out = self.cmd.output().expect("execute qioqio-harness binary");
        CmdOutput::from_output(out)
    }

    pub fn run_with_stdin(mut self, stdin_data: &[u8]) -> CmdOutput {
        self.cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = self.cmd.spawn().expect("spawn qioqio-harness binary");
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_data).expect("write stdin");
        }
        let out = child.wait_with_output().expect("wait qioqio-harness");
        CmdOutput::from_output(out)
    }

    pub fn run_json(self) -> (CmdOutput, Value) {
        let out = self.run();
        assert!(
            out.success,
            "qioqio-harness failed (exit={}):\nstdout:\n{}\nstderr:\n{}",
            out.status_code, out.stdout, out.stderr
        );
        let val = out.parse_json();
        (out, val)
    }
}
/// Probes `qioqio-harness bb-mcp` over real stdio NDJSON-RPC 2.0 pipes.
pub fn probe_bb_mcp_stdio(
    test_dir: &TestDir,
    bb_store: &Path,
    backend: &str,
    calls: &[(&str, Value)],
) -> Vec<Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    sanitize_cmd_env(&mut cmd, test_dir);
    let mut child = cmd
        .args(["bb-mcp", "--blackboard"])
        .arg(bb_store)
        .args(["--backend", backend])
        .current_dir(test_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn qioqio-harness bb-mcp");

    let mut stdin = child.stdin.take().expect("bb-mcp stdin");
    let stdout = child.stdout.take().expect("bb-mcp stdout");
    let mut reader = BufReader::new(stdout);

    let send = |stdin: &mut std::process::ChildStdin, v: Value| {
        let line = serde_json::to_string(&v).expect("serialize MCP msg");
        writeln!(stdin, "{line}").expect("write MCP line");
        stdin.flush().expect("flush MCP stdin");
    };

    let read_resp = |reader: &mut BufReader<std::process::ChildStdout>, expected_id: i64| -> Value {
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).expect("read MCP line");
            assert!(n > 0, "unexpected EOF from bb-mcp stdout waiting for id={expected_id}");
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(trimmed).expect("parse MCP JSON response");
            if val.get("id").and_then(Value::as_i64) == Some(expected_id) {
                return val;
            }
        }
    };

    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "e2e-probe", "version": "0.1.0" }
            }
        }),
    );
    let init_resp = read_resp(&mut reader, 1);
    assert!(
        init_resp.get("result").is_some(),
        "bb-mcp initialize failed: {init_resp}"
    );

    send(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    send(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
    );
    let list_resp = read_resp(&mut reader, 2);
    assert!(
        list_resp
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .is_some_and(|t| !t.is_empty()),
        "bb-mcp tools/list returned empty tools: {list_resp}"
    );

    let mut results = vec![init_resp, list_resp];
    for (req_id, (tool_name, args)) in (3_i64..).zip(calls.iter()) {
        send(
            &mut stdin,
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": { "name": tool_name, "arguments": args }
            }),
        );
        results.push(read_resp(&mut reader, req_id));
    }

    drop(stdin);
    let status = child.wait().expect("wait bb-mcp exit");
    assert!(status.success(), "bb-mcp exited nonzero: {status:?}");
    results
}
