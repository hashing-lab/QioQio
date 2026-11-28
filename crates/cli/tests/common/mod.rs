#![allow(dead_code)]

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

const AMBIENT_SCRUB_VARS: &[&str] = &[
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_MODEL",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_MODEL",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GEMINI_MODEL",
    "GEMINI_BASE_URL",
    "DEEPSEEK_API_KEY",
    "DEEPSEEK_MODEL",
    "DEEPSEEK_BASE_URL",
    "OPENROUTER_API_KEY",
    "OPEN_ROUTER_API_KEY",
    "OPENROUTER_MODEL",
    "OPENROUTER_BASE_URL",
    "XAI_API_KEY",
    "GROQ_API_KEY",
    "GROQ_MODEL",
    "COHERE_API_KEY",
    "MISTRAL_API_KEY",
    "OLLAMA_HOST",
    "QIOQIO_PROVIDER",
    "QIOQIO_MODEL",
    "QIOQIO_SANDBOX",
    "QIOQIO_CONFIG",
    "QIOQIO_NO_CONFIG",
    "QIOQIO_LANG",
    "QIOQIO_LOG",
    "QIOQIO_BLACKBOARD_PATH",
    "QIOQIO_AGENT_ID",
    "QIOQIO_DEFAULT_LEASE_SECS",
    "QIOQIO_HARNESS_BIN",
    "PI_CODING_AGENT_DIR",
    "CODEX_HOME",
    "OPENCODE_HOME",
    "CLAUDE_CONFIG_DIR",
    "GEMINI_CLI_HOME",
    "AIDER_CONF",
    "LC_ALL",
    "LC_MESSAGES",
    "NO_COLOR",
];

fn sanitize_cmd_env(cmd: &mut Command, test_dir: &TestDir) {
    for var in AMBIENT_SCRUB_VARS {
        cmd.env_remove(var);
    }
    for (k, _) in env::vars_os() {
        if let Some(s) = k.to_str()
            && (s.ends_with("_API_KEY") || s.ends_with("_AUTH_TOKEN"))
        {
            cmd.env_remove(&k);
        }
    }
    cmd.env("QIOQIO_OFFLINE", "1");
    cmd.env("HOME", test_dir.home_dir());
    cmd.env("QIOQIO_HOME", test_dir.qioqio_home());
    cmd.env("XDG_CONFIG_HOME", test_dir.home_dir().join(".config"));
    cmd.env("XDG_DATA_HOME", test_dir.home_dir().join(".local/share"));
    cmd.env("XDG_STATE_HOME", test_dir.home_dir().join(".local/state"));
    cmd.env("XDG_CACHE_HOME", test_dir.home_dir().join(".cache"));
    cmd.env("LANG", "C.UTF-8");
    #[cfg(windows)]
    cmd.env("USERPROFILE", test_dir.home_dir());
}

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

    pub fn qioqio_home(&self) -> PathBuf {
        self.home_dir().join(".qioqio")
    }

    fn write_home_file(&self, rel_under_home: &str, content: &str) -> PathBuf {
        let p = self.home_dir().join(rel_under_home);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs inside isolated HOME");
        }
        fs::write(&p, content).expect("write file inside isolated HOME");
        p
    }

    pub fn write_qioqio_config(&self, content: &str) -> PathBuf {
        self.write_home_file(".qioqio/config.toml", content)
    }

    pub fn write_qioqio_credentials(&self, content: &str) -> PathBuf {
        self.write_home_file(".qioqio/credentials.toml", content)
    }

    pub fn write_fake_pi_auth(&self, auth_json: &str) -> PathBuf {
        self.write_home_file(".pi/agent/auth.json", auth_json)
    }

    pub fn write_fake_pi_models(&self, models_json: &str) -> PathBuf {
        self.write_home_file(".pi/agent/models.json", models_json)
    }

    pub fn write_fake_opencode_auth(&self, auth_json: &str) -> PathBuf {
        self.write_home_file(".local/share/opencode/auth.json", auth_json)
    }

    pub fn write_fake_codex_auth(&self, auth_json: &str, config_toml: Option<&str>) -> PathBuf {
        if let Some(cfg) = config_toml {
            self.write_home_file(".codex/config.toml", cfg);
        }
        self.write_home_file(".codex/auth.json", auth_json)
    }

    pub fn write_fake_claude_creds(
        &self,
        creds_json: &str,
        settings_json: Option<&str>,
    ) -> PathBuf {
        if let Some(settings) = settings_json {
            self.write_home_file(".claude/settings.json", settings);
        }
        self.write_home_file(".claude/.credentials.json", creds_json)
    }

    pub fn write_fake_gemini_env(&self, dotenv: &str) -> PathBuf {
        self.write_home_file(".gemini/.env", dotenv)
    }

    pub fn write_fake_aider_conf(&self, yaml: &str) -> PathBuf {
        self.write_home_file(".aider.conf.yml", yaml)
    }

    pub fn write_fake_bin(&self, name: &str, script_body: &str) -> PathBuf {
        let bin_dir = self.mkdir(".fake_bin");
        let bin_path = bin_dir.join(name);
        fs::write(&bin_path, script_body).expect("write fake binary inside TestDir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&bin_path)
                .expect("stat fake binary")
                .permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin_path, perms).expect("chmod 0o755 fake binary");
        }
        bin_path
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
    cmd: Command,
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

/// Interactive step executed inside `PtyChatDriver` (`HarnessCmd::run_in_pty`).
pub enum PtyStep {
    SleepMs(u64),
    SendBytes(Vec<u8>),
    SendLineCr(String),
    WaitForFile {
        path: PathBuf,
        timeout_ms: u64,
    },
    WriteFile {
        path: PathBuf,
        content: String,
    },
    WaitForFileContains {
        path: PathBuf,
        substr: String,
        min_count: usize,
        timeout_ms: u64,
    },
    WaitForPtyContains {
        substr: String,
        timeout_ms: u64,
    },
    WaitForRawPtyContains {
        substr: String,
        timeout_ms: u64,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    SendSigint,
}

impl PtyStep {
    pub fn ctrl(ch: char) -> Self {
        let upper = ch.to_ascii_uppercase();
        assert!(
            ('@'..='_').contains(&upper),
            "unsupported Ctrl key: {ch}"
        );
        Self::SendBytes(vec![(upper as u8) - b'@'])
    }

    pub fn alt(ch: char) -> Self {
        let mut bytes = vec![0x1b];
        let mut buf = [0u8; 4];
        bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        Self::SendBytes(bytes)
    }

    pub fn esc() -> Self {
        Self::SendBytes(vec![0x1b])
    }

    pub fn bracketed_paste(text: &str) -> Self {
        let mut bytes = Vec::with_capacity(text.len() + 12);
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        Self::SendBytes(bytes)
    }
}

pub struct PtyOutcome {
    pub status_code: i32,
    pub raw_bytes: Vec<u8>,
    pub cooked_restored: bool,
}

impl PtyOutcome {
    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.raw_bytes).into_owned()
    }

    pub fn stripped_text(&self) -> String {
        strip_ansi_escapes(&self.text_lossy())
    }

    pub fn contains_raw(&self, needle: &[u8]) -> bool {
        if needle.is_empty() {
            return true;
        }
        self.raw_bytes.windows(needle.len()).any(|w| w == needle)
    }

    pub fn contains_osc52(&self) -> bool {
        self.contains_raw(b"\x1b]52;")
    }

    pub fn extract_osc52_payload(&self) -> Option<String> {
        let prefix = b"\x1b]52;";
        let mut idx = 0usize;
        let mut last_decoded: Option<String> = None;
        while let Some(rel) = self.raw_bytes[idx..]
            .windows(prefix.len())
            .position(|w| w == prefix)
        {
            let start = idx + rel + prefix.len();
            if let Some(semi) = self.raw_bytes[start..].iter().position(|&b| b == b';') {
                let b64_start = start + semi + 1;
                let rest = &self.raw_bytes[b64_start..];
                let end_rel = rest
                    .iter()
                    .position(|&b| b == 0x07)
                    .into_iter()
                    .chain(rest.windows(2).position(|w| w == b"\x1b\\"))
                    .min();
                if let Some(end) = end_rel
                    && let Ok(b64_str) = std::str::from_utf8(&rest[..end])
                    && let Some(decoded) = try_decode_base64(b64_str)
                {
                    last_decoded = Some(String::from_utf8_lossy(&decoded).into_owned());
                }
            }
            idx = start;
        }
        last_decoded
    }

    pub fn contains_bell(&self) -> bool {
        self.raw_bytes.contains(&0x07)
    }

    pub fn contains_osc9(&self) -> bool {
        self.contains_raw(b"\x1b]9;")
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

fn try_decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 {
            return None;
        }
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk.len() > 2 && chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk.len() > 3 && chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

fn decode_base64(input: &str) -> Vec<u8> {
    try_decode_base64(input).expect("valid base64")
}

pub fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn assert_session_log_clean(
    session_dir: &Path,
    require_non_empty: bool,
    forbidden_secrets: &[&str],
) {
    let log_path = session_dir.join("session.log");
    assert!(
        log_path.exists(),
        "expected session.log at '{}'",
        log_path.display()
    );
    let content = fs::read_to_string(&log_path).unwrap_or_else(|e| {
        panic!("failed to read session.log '{}': {e}", log_path.display())
    });
    if require_non_empty {
        assert!(
            !content.trim().is_empty(),
            "expected non-empty session.log at '{}'",
            log_path.display()
        );
    }
    for secret in forbidden_secrets {
        assert!(
            !content.contains(secret),
            "session.log '{}' leaked unredacted secret '{secret}'",
            log_path.display()
        );
    }
}

pub fn assert_stdout_free_of_tracing(stdout: &str) {
    for line in stdout.lines() {
        let stripped = strip_ansi_escapes(line);
        let trimmed = stripped.trim_start();
        let has_level_prefix = ["INFO ", "DEBUG ", "WARN ", "ERROR ", "TRACE "]
            .iter()
            .any(|lvl| trimmed.starts_with(lvl));
        let has_ts_level = trimmed.starts_with("20")
            && [
                "Z  INFO ", "Z INFO ", "Z  DEBUG ", "Z DEBUG ", "Z  WARN ", "Z WARN ",
                "Z  ERROR ", "Z ERROR ", "Z  TRACE ", "Z TRACE ",
            ]
            .iter()
            .any(|marker| trimmed.contains(marker));
        assert!(
            !has_level_prefix && !has_ts_level,
            "stdout leaked tracing_subscriber log line: {trimmed}\nfull stdout:\n{stdout}"
        );
    }
}

pub fn assert_lineage_excludes(events: &[Value], head_id: &str, excluded_substr: &str) {
    let lineage = walk_lineage(events, head_id);
    for ev in lineage {
        let serialized = serde_json::to_string(ev).expect("serialize event");
        assert!(
            !serialized.contains(excluded_substr),
            "active lineage under head '{head_id}' unexpectedly contains '{excluded_substr}': {serialized}"
        );
    }
}

pub fn assert_pty_restored(raw_pty_bytes: &[u8], cooked_restored: bool) {
    let raw_text = String::from_utf8_lossy(raw_pty_bytes);
    assert!(
        cooked_restored,
        "PTY slave_fd was NOT restored to cooked/echo mode (ICANON & ECHO)"
    );
    assert!(
        raw_text.contains("\x1b[?1049l"),
        "PTY output missing LeaveAlternateScreen (\\x1b[?1049l)"
    );
    assert!(
        raw_text.contains("\x1b[?25h"),
        "PTY output missing cursor::Show (\\x1b[?25h)"
    );
}

pub fn assert_file_mode_0600(path: &Path) {
    assert!(
        path.exists(),
        "expected file '{}' to exist for 0600 permission check",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)
            .unwrap_or_else(|e| panic!("stat '{}': {e}", path.display()))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode,
            0o600,
            "expected 0600 permissions on '{}', got {mode:#o}",
            path.display()
        );
    }
}

pub fn tui_buffer_text(backend: &ratatui::backend::TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let w = unicode_width::UnicodeWidthStr::width(sym);
            x += w.max(1) as u16;
        }
        out.push('\n');
    }
    out
}
