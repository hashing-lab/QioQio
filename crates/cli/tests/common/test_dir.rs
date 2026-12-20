use super::*;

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

pub(crate) fn sanitize_cmd_env(cmd: &mut Command, test_dir: &TestDir) {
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

/// Computes the 6-character 64-bit FNV-1a hex hash matching `read` line headers.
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
