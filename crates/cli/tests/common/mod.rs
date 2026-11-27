#![allow(dead_code)]

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

const AMBIENT_API_KEY_VARS: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "DEEPSEEK_API_KEY",
    "OPENROUTER_API_KEY",
    "XAI_API_KEY",
    "GROQ_API_KEY",
    "COHERE_API_KEY",
    "MISTRAL_API_KEY",
];

/// Pure-`std` RAII temporary workspace directory (no external `tempfile` crate).
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    pub fn new(prefix: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = env::temp_dir().join(format!("qioqio_e2e_{prefix}_{pid}_{seq}"));
        fs::create_dir_all(&dir).expect("create isolated TestDir");
        let home = dir.join(".isolated_home");
        fs::create_dir_all(&home).expect("create isolated HOME inside TestDir");
        Self { path: dir }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn home_dir(&self) -> PathBuf {
        self.path.join(".isolated_home")
    }

    pub fn child(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }

    pub fn mkdir(&self, rel: &str) -> PathBuf {
        let p = self.child(rel);
        fs::create_dir_all(&p).expect("mkdir inside TestDir");
        p
    }

    pub fn write_file(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.child(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs in TestDir");
        }
        fs::write(&p, content).expect("write file inside TestDir");
        p
    }

    pub fn read_file(&self, rel: &str) -> String {
        fs::read_to_string(self.child(rel)).expect("read file inside TestDir")
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.child(rel).exists()
    }

    /// Initializes a clean offline git repository inside `TestDir` with an initial commit.
    pub fn init_git_repo(&self) {
        self.write_file(".gitignore", ".qioqio/\ntarget/\n");
        if !self.exists("README.md") {
            self.write_file("README.md", "# test repo\n");
        }
        run_git(self.path(), &["init", "-b", "main"]);
        run_git(self.path(), &["config", "user.email", "test@qioqio.local"]);
        run_git(self.path(), &["config", "user.name", "QioQio Test"]);
        run_git(self.path(), &["add", "."]);
        run_git(self.path(), &["commit", "-m", "initial commit"]);
    }

    /// Creates a `SKILL.md` with YAML frontmatter and optional `references/appendix.md` for M02 tests.
    pub fn write_skill_md(
        &self,
        skill_name: &str,
        description: &str,
        body: &str,
        appendix: Option<&str>,
    ) -> PathBuf {
        let dir = self.mkdir(&format!(".agents/skills/{skill_name}"));
        let frontmatter = if let Some(app) = appendix {
            let ref_dir = dir.join("references");
            fs::create_dir_all(&ref_dir).expect("create skill references dir");
            fs::write(ref_dir.join("appendix.md"), app).expect("write skill references/appendix.md");
            format!(
                "---\nname: {skill_name}\ndescription: {description}\nappendices:\n  default: references/appendix.md\n---\n\n{body}\n"
            )
        } else {
            format!("---\nname: {skill_name}\ndescription: {description}\n---\n\n{body}\n")
        };
        let skill_path = dir.join("SKILL.md");
        fs::write(&skill_path, frontmatter).expect("write SKILL.md");
        skill_path
    }
}

/// Computes the 6-character 64-bit FNV-1a hex hash matching `hashline_edit`.
pub fn line_hash(line: &str) -> String {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &b in line.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    let hex = format!("{hash:016x}");
    hex[..6].to_owned()
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("invoke git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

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
    cmd: Command,
}

impl HarnessCmd {
    pub fn new(test_dir: &TestDir) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
        for var in AMBIENT_API_KEY_VARS {
            cmd.env_remove(var);
        }
        cmd.env("QIOQIO_OFFLINE", "1");
        cmd.env("HOME", test_dir.home_dir());
        cmd.env("XDG_CONFIG_HOME", test_dir.home_dir().join(".config"));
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

/// Deterministic offline Mock LLM script builder consumed via `--mock-script`.
pub struct MockScriptBuilder {
    turns: Vec<Value>,
}

impl MockScriptBuilder {
    pub fn new() -> Self {
        Self { turns: Vec::new() }
    }

    pub fn push_text(mut self, role: &str, text: &str) -> Self {
        self.turns.push(json!({
            "role": role,
            "action": "response",
            "response": {
                "model": "mock-model",
                "content": text,
                "reasoning_content": null,
                "tool_calls": [],
                "usage": {
                    "input_tokens": 20,
                    "output_tokens": 12,
                    "cached_tokens": 8,
                    "cache_creation_tokens": 0,
                    "reasoning_tokens": 0
                },
                "finish_reason": "stop"
            }
        }));
        self
    }

    pub fn push_tool_calls(mut self, role: &str, content: &str, tool_calls: Vec<Value>) -> Self {
        self.turns.push(json!({
            "role": role,
            "action": "response",
            "response": {
                "model": "mock-model",
                "content": content,
                "reasoning_content": null,
                "tool_calls": tool_calls,
                "usage": {
                    "input_tokens": 30,
                    "output_tokens": 18,
                    "cached_tokens": 16,
                    "cache_creation_tokens": 0,
                    "reasoning_tokens": 4
                },
                "finish_reason": "tool_calls"
            }
        }));
        self
    }

    pub fn push_usage_text(
        mut self,
        role: &str,
        model: &str,
        text: &str,
        reasoning: Option<&str>,
        tokens: (u64, u64, u64),
    ) -> Self {
        let (input_tokens, output_tokens, reasoning_tokens) = tokens;
        self.turns.push(json!({
            "role": role,
            "action": "response",
            "response": {
                "model": model,
                "content": text,
                "reasoning_content": reasoning,
                "tool_calls": [],
                "usage": {
                    "input_tokens": input_tokens,
                    "output_tokens": output_tokens,
                    "cached_tokens": 0,
                    "cache_creation_tokens": 0,
                    "reasoning_tokens": reasoning_tokens
                },
                "finish_reason": "stop"
            }
        }));
        self
    }

    pub fn push_transient_error(mut self, role: &str, code: u16, msg: &str) -> Self {
        self.turns.push(json!({
            "role": role,
            "action": "error",
            "error": {
                "kind": if code == 429 { "transient_rate_limit" } else { "transient_unavailable" },
                "code": code,
                "message": format!("[transient:{code}] {msg}")
            }
        }));
        self
    }

    pub fn push_permanent_error(mut self, role: &str, msg: &str) -> Self {
        self.turns.push(json!({
            "role": role,
            "action": "error",
            "error": {
                "kind": "permanent",
                "message": format!("[permanent] {msg}")
            }
        }));
        self
    }

    pub fn build(&self) -> Value {
        json!({
            "schema_version": 1,
            "turns": self.turns,
        })
    }

    pub fn write_to(&self, dir: &TestDir, rel: &str) -> PathBuf {
        let json_str = serde_json::to_string_pretty(&self.build()).expect("serialize mock script");
        dir.write_file(rel, &json_str)
    }
}

pub fn tool_call(call_id: &str, name: &str, arguments: Value) -> Value {
    json!({
        "call_id": call_id,
        "name": name,
        "arguments": arguments,
    })
}

/// Specification for a single task inside `EvalSuiteBuilder`.
pub struct EvalTaskSpec<'a> {
    pub id: &'a str,
    pub profile: &'a str,
    pub model_profile: &'a str,
    pub prompt: &'a str,
    pub mock_script: &'a Path,
    pub repeats: usize,
    pub required_files: &'a [&'a str],
}

/// Offline evaluation suite manifest builder for `qioqio-harness eval`.
pub struct EvalSuiteBuilder {
    suite_name: String,
    tasks: Vec<Value>,
}

impl EvalSuiteBuilder {
    pub fn new(suite_name: &str) -> Self {
        Self {
            suite_name: suite_name.to_owned(),
            tasks: Vec::new(),
        }
    }

    pub fn add_task(mut self, spec: EvalTaskSpec<'_>) -> Self {
        self.tasks.push(json!({
            "id": spec.id,
            "profile": spec.profile,
            "model_profile": spec.model_profile,
            "prompt": spec.prompt,
            "mock_script": spec.mock_script,
            "repeats": spec.repeats,
            "expected": {
                "must_pass_verification": true,
                "required_files": spec.required_files,
            }
        }));
        self
    }

    pub fn write_to(&self, dir: &TestDir, rel: &str) -> PathBuf {
        let doc = json!({
            "schema_version": 1,
            "suite_name": self.suite_name,
            "tasks": self.tasks,
        });
        let s = serde_json::to_string_pretty(&doc).expect("serialize eval suite");
        dir.write_file(rel, &s)
    }
}

pub fn read_events_jsonl(path: &Path) -> Vec<Value> {
    let content = fs::read_to_string(path).unwrap_or_else(|e| {
        panic!("failed to read events JSONL {}: {e}", path.display())
    });
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(idx, line)| {
            serde_json::from_str(line).unwrap_or_else(|e| {
                panic!("invalid JSON at line {} of {}: {e}\nline={line}", idx + 1, path.display())
            })
        })
        .collect()
}

pub fn read_head_file(log_path: &Path) -> Option<String> {
    let head_path = PathBuf::from(format!("{}.head", log_path.display()));
    let content = fs::read_to_string(&head_path).unwrap_or_else(|e| {
        panic!("failed to read head sidecar {}: {e}", head_path.display())
    });
    let val: Value = serde_json::from_str(&content).expect("parse .head sidecar JSON");
    val.get("head").and_then(Value::as_str).map(str::to_owned)
}

pub fn count_payload_type(events: &[Value], payload_type: &str) -> usize {
    events
        .iter()
        .filter(|ev| {
            ev.get("payload")
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
                == Some(payload_type)
        })
        .count()
}

pub fn walk_lineage<'a>(events: &'a [Value], tip_id: &str) -> Vec<&'a Value> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(tip_id.to_owned());
    while let Some(id) = cur {
        assert!(seen.insert(id.clone()), "cycle detected at event id {id}");
        let ev = events
            .iter()
            .find(|e| e.get("id").and_then(Value::as_str) == Some(id.as_str()))
            .unwrap_or_else(|| panic!("missing event id '{id}' in lineage"));
        chain.push(ev);
        cur = ev
            .get("parent_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    chain.reverse();
    chain
}

pub fn assert_prefix_hash_stable(events: &[Value]) {
    let hashes: Vec<&str> = events
        .iter()
        .filter_map(|ev| {
            let p = ev.get("payload")?;
            if p.get("type")?.as_str()? == "model_request" {
                p.get("static_prefix_hash")?.as_str()
            } else {
                None
            }
        })
        .collect();
    assert!(
        !hashes.is_empty(),
        "expected at least one model_request event to verify prefix stability"
    );
    let first = hashes[0];
    for h in &hashes {
        assert_eq!(
            *h, first,
            "KV-cache static_prefix_hash mutated from '{first}' to '{h}'"
        );
    }
}

/// Writes an overlay TOML file under `TestDir`.
pub fn write_overlay_toml(dir: &TestDir, rel: &str, body: &str) -> PathBuf {
    dir.write_file(rel, body)
}

/// Writes a local-sandbox / empty-stop-verifier overlay for offline `software-dev` tests
/// running inside a non-git, non-Cargo `TestDir`.
pub fn write_local_dev_overlay(dir: &TestDir, rel: &str) -> PathBuf {
    write_overlay_toml(
        dir,
        rel,
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    )
}

/// Probes `qioqio-harness bb-mcp` over real stdio NDJSON-RPC 2.0 pipes.
pub fn probe_bb_mcp_stdio(
    test_dir: &TestDir,
    bb_store: &Path,
    backend: &str,
    calls: &[(&str, Value)],
) -> Vec<Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    for var in AMBIENT_API_KEY_VARS {
        cmd.env_remove(var);
    }
    let mut child = cmd
        .args(["bb-mcp", "--blackboard"])
        .arg(bb_store)
        .args(["--backend", backend])
        .env("QIOQIO_OFFLINE", "1")
        .env("HOME", test_dir.home_dir())
        .env("XDG_CONFIG_HOME", test_dir.home_dir().join(".config"))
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
