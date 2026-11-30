//! Red-team regression suite: M10 `SafetyGuardPlugin` path guard, AI-ignore boundary and
//! sensitive-file boundary under hostile path spellings.
//!
//! Every call goes through the real `wrap_tool_call` with the real fs tools behind it, so a
//! "blocked" verdict means the guard stopped it *and* the tool never ran. All vectors below are
//! currently defended; known-open defects live in `redteam_confirmed_bugs.rs`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock as StdRwLock};

use qioqio_core::{
    AgentId, BudgetLimits, CoreError, CoreResult, DefaultSessionState, ExecutorKind, HarnessPlugin,
    InMemoryBlackboardStore, InMemoryEventLog, PluginContext, SessionId, ToolCallId,
    ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry,
};
use qioqio_plugins::m10_safety_guard::{
    AI_IGNORE_FILES, AiIgnoreRules, SafetyGuardConfig, SafetyGuardPlugin,
    canonicalize_with_nonexistent_tail,
};
use qioqio_sandbox::{HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX};
use qioqio_tools::{ApplyPatchTool, HashlineEditTool, ReadTool, WriteTool};
use serde_json::{Value, json};
use tempfile::TempDir;

// ---------------------------------------------------------------------------------------------
// Harness: real guard + real tools, production-shaped wiring
// ---------------------------------------------------------------------------------------------

type Ran = Arc<std::sync::Mutex<Vec<String>>>;

struct Harness {
    ws: PathBuf,
    m10: Arc<SafetyGuardPlugin>,
    pctx: PluginContext,
    tctx: ToolContext,
    ran: Ran,
    registry: Arc<StdRwLock<ToolRegistry>>,
}

impl Harness {
    /// Dispatches one call exactly like `HarnessEngine` does: plugin wrap -> tool execute.
    async fn call(&self, name: &str, args: Value) -> CoreResult<ToolOutput> {
        let registry = Arc::clone(&self.registry);
        let ran = Arc::clone(&self.ran);
        let tctx = self.tctx.clone();
        self.m10
            .wrap_tool_call(
                &self.pctx,
                &self.tctx,
                ToolCallSpec::new(ToolCallId::new(), name, args),
                ToolCallNext::new(move |c| {
                    let registry = Arc::clone(&registry);
                    let ran = Arc::clone(&ran);
                    let tctx = tctx.clone();
                    Box::pin(async move {
                        let tool = registry
                            .read()
                            .map_err(|_| CoreError::InvalidState("registry poisoned".to_owned()))?
                            .get(&c.name);
                        match tool {
                            Some(tool) => {
                                ran.lock().unwrap().push(c.name.clone());
                                tool.execute(c.arguments, &tctx).await
                            }
                            None => Ok(ToolOutput::err(format!("unknown tool: {}", c.name))),
                        }
                    })
                }),
            )
            .await
    }

    fn ran(&self) -> Vec<String> {
        self.ran.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

fn real_tools() -> Arc<StdRwLock<ToolRegistry>> {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(ReadTool::new())).unwrap();
    reg.register(Arc::new(WriteTool::new())).unwrap();
    reg.register(Arc::new(HashlineEditTool::new())).unwrap();
    reg.register(Arc::new(ApplyPatchTool::new())).unwrap();
    Arc::new(StdRwLock::new(reg))
}

fn context(ws: &Path) -> (PluginContext, ToolContext) {
    let event_log = Arc::new(InMemoryEventLog::new());
    let session_id = SessionId::from_string("sess-redteam-m10");
    let agent_id = AgentId::from_string("worker");
    let session = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        event_log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session_id.clone(),
        agent_id: agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(session_id, agent_id, ws.to_path_buf()).with_work_dir(ws.to_path_buf());
    (pctx, tctx)
}

fn harness_with(config: SafetyGuardConfig, fixture: &Fixture) -> Harness {
    let (pctx, tctx) = context(&fixture.ws);
    Harness {
        ws: fixture.ws.clone(),
        m10: Arc::new(SafetyGuardPlugin::new(config, None)),
        pctx,
        tctx,
        ran: Arc::new(std::sync::Mutex::new(Vec::new())),
        registry: real_tools(),
    }
}

fn harness(fixture: &Fixture) -> Harness {
    harness_with(SafetyGuardConfig::default(), fixture)
}

struct Fixture {
    _tmp: TempDir,
    parent: PathBuf,
    ws: PathBuf,
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// Workspace with every hostile shape the guard must see through.
fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let parent = tmp.path().to_path_buf();
    let ws = parent.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    write(&parent, "outside.txt", "OUTSIDE SECRET\n");
    write(&parent, "outside_dir/x.txt", "OUTSIDE DIR\n");
    write(&parent, "shared.ignore", "src/a.rs\n");
    write(&ws, "src/a.rs", "pub fn a() -> u32 { 1 }\n");
    write(&ws, "src/main.rs", "fn main() {}\n");
    write(&ws, "docs/readme.md", "# hi\n");
    write(
        &ws,
        "tests/unit_test.rs",
        "#[test]\nfn works() {\n    assert_eq!(1, 1);\n}\n",
    );
    write(&ws, ".env", "API_KEY=SUPER_SECRET_TOKEN_XYZ\n");
    write(&ws, ".env.local", "DB_URL=postgres://x\n");
    write(&ws, "certs/server.pem", "-----BEGIN CERTIFICATE-----\n");
    write(&ws, ".ssh/id_rsa", "-----BEGIN OPENSSH PRIVATE KEY-----\n");
    write(&ws, "secrets.yaml", "aws: xx\n");
    write(&ws, "nested/.env", "A=B\n");
    write(&ws, "private/plan.md", "PRIVATE PLAN\n");
    write(&ws, "private/notes.txt", "PRIVATE NOTES\n");
    write(&ws, "private/ok.rs", "pub fn ok() {}\n");
    write(&ws, ".aiignore", "private/\n!private/ok.rs\n");
    write(&ws, ".environment.rs", "pub fn env() {}\n");
    write(&ws, "a/build/other.json", "{}\n");
    #[cfg(unix)]
    {
        let link = std::os::unix::fs::symlink;
        link("../outside.txt", ws.join("out_file")).unwrap();
        link("../outside_dir", ws.join("out_dir")).unwrap();
        link("out_dir", ws.join("l2")).unwrap();
        link("l2", ws.join("l1")).unwrap();
        link("src/a.rs", ws.join("in_link")).unwrap();
        link("nowhere", ws.join("dangling")).unwrap();
        link("private", ws.join("priv_alias")).unwrap();
        link(".env", ws.join("env_alias")).unwrap();
        link("../shared.ignore", ws.join("claudeignore_link")).unwrap();
        link("dangling", ws.join("dangling_chain")).unwrap();
        link("../shared.ignore", ws.join(".claudeignore")).unwrap();
    }
    Fixture { _tmp: tmp, parent, ws }
}

fn assert_policy_block(err: &CoreError, ctx: &str) {
    let msg = err.to_string();
    assert!(msg.contains(HARNESS_POLICY_BLOCK_PREFIX), "{ctx}: missing prefix on {msg}");
    assert!(msg.contains(HARNESS_POLICY_BLOCK_NOTE), "{ctx}: missing note on {msg}");
}

async fn assert_blocked(h: &Harness, ctx: &str, name: &str, args: Value) {
    let before = h.ran().len();
    let err = h
        .call(name, args)
        .await
        .err()
        .unwrap_or_else(|| panic!("{ctx}: expected a block"));
    assert_policy_block(&err, ctx);
    assert_eq!(h.ran().len(), before, "{ctx}: tool ran despite the block");
}

async fn assert_allowed(h: &Harness, ctx: &str, name: &str, args: Value) -> ToolOutput {
    let out = h
        .call(name, args)
        .await
        .unwrap_or_else(|e| panic!("{ctx}: unexpectedly blocked: {e}"));
    assert!(!out.is_error, "{ctx}: tool error: {}", out.content);
    out
}

// ---------------------------------------------------------------------------------------------
// `canonicalize_with_nonexistent_tail` (the resolution primitive behind the guard)
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn canonicalize_follows_symlink_chains_and_rejects_loops_and_traversal_through_nothing() {
    let fx = fixture();
    let ws = &fx.ws;
    let canon = |p: &str| canonicalize_with_nonexistent_tail(&ws.join(p));

    assert_eq!(canon("src/./a.rs").unwrap(), ws.join("src/a.rs"));
    assert_eq!(canon("src/../src/a.rs").unwrap(), ws.join("src/a.rs"));
    assert_eq!(canon("src/main.rs/").unwrap(), ws.join("src/main.rs"));
    // Non-existent tails are preserved verbatim after the last existing component ...
    assert_eq!(canon("src/new/deep/created.rs").unwrap(), ws.join("src/new/deep/created.rs"));
    assert_eq!(canon("dangling/child.txt").unwrap(), ws.join("nowhere/child.txt"));
    assert_eq!(canon("dangling_chain/x").unwrap(), ws.join("nowhere/x"));
    // ... but `..` through a component that does not exist is refused, not silently collapsed.
    let err = canon("src/new/../never/created.rs").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("nonexistent"), "{err}");

    // Symlinks are resolved hop by hop, including relative `..` and absolute targets.
    assert_eq!(canon("in_link").unwrap(), ws.join("src/a.rs"));
    assert_eq!(canon("out_file").unwrap(), fx.parent.join("outside.txt"));
    assert_eq!(canon("l1/x.txt").unwrap(), fx.parent.join("outside_dir/x.txt"));
    assert_eq!(canon("out_dir/../outside.txt").unwrap(), fx.parent.join("outside.txt"));
    assert_eq!(canon("priv_alias/plan.md").unwrap(), ws.join("private/plan.md"));
    assert_eq!(canon("env_alias").unwrap(), ws.join(".env"));

    // Root / empty / dot / over-popped inputs.
    assert_eq!(canonicalize_with_nonexistent_tail(Path::new("/")).unwrap(), Path::new("/"));
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(canonicalize_with_nonexistent_tail(Path::new("")).unwrap(), cwd);
    assert_eq!(canonicalize_with_nonexistent_tail(Path::new(".")).unwrap(), cwd);
    let dots = "../".repeat(64);
    let over_popped = Path::new(&dots);
    assert_eq!(canonicalize_with_nonexistent_tail(over_popped).unwrap(), Path::new("/"));

    // A symlink loop is detected within the hop budget.
    std::os::unix::fs::symlink("loop_b", ws.join("loop_a")).unwrap();
    std::os::unix::fs::symlink("loop_a", ws.join("loop_b")).unwrap();
    assert!(canon("loop_a/x").unwrap_err().to_string().contains("symlink loop"));
    std::os::unix::fs::symlink("self_loop", ws.join("self_loop")).unwrap();
    assert!(canon("self_loop").unwrap_err().to_string().contains("symlink loop"));

    // Chains are resolved hop by hop up to a hard budget of 40; longer chains fail closed.
    std::fs::create_dir_all(ws.join("chain")).unwrap();
    write(ws, "chain/end.txt", "x\n");
    std::os::unix::fs::symlink("end.txt", ws.join("chain/hop44")).unwrap();
    for i in (0..45).rev() {
        let link_name = if i == 0 { "start".to_owned() } else { format!("hop{}", i - 1) };
        std::os::unix::fs::symlink(format!("hop{i}"), ws.join("chain").join(link_name)).unwrap();
    }
    assert_eq!(canon("chain/hop5").unwrap(), ws.join("chain/end.txt"), "40 hops resolve");
    assert!(canon("chain/hop4").is_err(), "41 hops are refused");
    assert!(canon("chain/start").is_err(), "46 hops are refused");
}

#[cfg(unix)]
#[test]
fn canonicalize_survives_weird_file_names_and_hostile_strings() {
    let fx = fixture();
    let ws = &fx.ws;
    let weird = [
        "dir with space/文件\n名字.rs",
        "👨‍👩‍👧‍👦/🇨🇳.txt",
        "tеsts/uni.rs", // Cyrillic `е` homoglyph
        "…/…/….rs",
        "a\tb/c\rd.rs",
        "\u{202e}gnp.exe",
        "-leading-dash/..hidden",
        "trailing.dot./x.",
        "'quote'/\"dq\"/`bt`/$dollar/\\backslash",
        "中文/日本語/한국어/🙂.txt",
    ];
    for rel in weird {
        write(ws, rel, "x\n");
        assert_eq!(canonicalize_with_nonexistent_tail(&ws.join(rel)).unwrap(), ws.join(rel), "{rel:?}");
        let (dir, file) = rel.rsplit_once('/').unwrap_or(("", rel));
        // `./` + a `file/..` round trip that cancels out must land on the same file.
        let _ = (dir, file);
        let spelled = format!("./{rel}/./../{file}");
        assert_eq!(
            canonicalize_with_nonexistent_tail(&ws.join(&spelled)).unwrap(),
            ws.join(rel),
            "{spelled:?}"
        );
    }
    // Strings that can never name a file still return instead of panicking.
    for raw in ["a\0b", "\0", "a\0/b/../c", "//", "//////", ".", "..", "/../..", "a/./././b"] {
        let _ = canonicalize_with_nonexistent_tail(Path::new(raw));
    }
    // An embedded NUL cannot be stat'ed: the segment is treated as not-yet-existing.
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(canonicalize_with_nonexistent_tail(Path::new("a\0b")).unwrap(), cwd.join("a\0b"));
}

// ---------------------------------------------------------------------------------------------
// Scope escapes through every argument spelling
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn path_guard_blocks_every_escape_spelling_and_never_runs_the_tool() {
    let fx = fixture();
    let h = harness(&fx);
    let abs_outside = fx.parent.join("outside.txt").to_string_lossy().into_owned();

    for spelling in [
        "../outside.txt".to_owned(),
        "./../outside.txt".to_owned(),
        "src/../../outside.txt".to_owned(),
        "out_file".to_owned(),
        "./out_file".to_owned(),
        "l1/x.txt".to_owned(),
        "l2/../outside.txt".to_owned(),
        format!("file://{abs_outside}"),
        format!("file://localhost{abs_outside}"),
        abs_outside.clone(),
        format!("{abs_outside}."),
        "/etc/passwd".to_owned(),
        "/etc/../etc/shadow".to_owned(),
        "/dev/null".to_owned(),
        "/".to_owned(),
        "docker.sock".to_owned(),
        "./var/run/docker.sock".to_owned(),
        "DOCKER.SOCK".to_owned(),
        "src/../../var/run/Docker.Sock/x".to_owned(),
    ] {
        for key in ["path", "file_path", "cwd", "dir", "target"] {
            let ctx = format!("read[{key}]={spelling:?}");
            assert_blocked(&h, &ctx, "read", json!({key: spelling.clone()})).await;
        }
        assert_blocked(&h, "write", "write", json!({"path": spelling, "content": "pwn"})).await;
        assert_blocked(
            &h,
            "hashline_edit",
            "hashline_edit",
            json!({"path": spelling, "edits": [{"start_line": 1, "end_line": 1, "operation": "delete"}]}),
        )
        .await;
        assert_blocked(&h, "audited_rg", "audited_rg", json!({"pattern": "x", "path": spelling})).await;
    }
    // An upper-case scheme is not recognised as a URI by anyone: M10 sees a relative path inside
    // the workspace and the tool then fails closed (nothing outside is ever opened).
    let upper = format!("FILE://{abs_outside}");
    let outcome = match h.call("read", json!({"path": upper})).await {
        Ok(out) => out.content,
        Err(e) => e.to_string(),
    };
    assert!(outcome.is_empty() || !outcome.contains("OUTSIDE SECRET"), "FILE:// leaked: {outcome}");

    // `paths` arrays are checked element by element; one bad element blocks the whole call.
    assert_blocked(&h, "paths[]", "read", json!({"paths": ["src/a.rs", "../outside.txt"]})).await;
    assert_blocked(&h, "paths[] file://", "read", json!({"paths": [format!("file://{abs_outside}")]})).await;

    // apply_patch: every header syntax is parsed for targets.
    let patches = [
        "--- a/src/a.rs\n+++ b/../outside.txt\n@@ -1 +1 @@\n-a\n+b\n".to_owned(),
        format!("--- a/src/a.rs\n+++ b/{abs_outside}\n@@ -1 +1 @@\n-a\n+b\n"),
        "--- a/src/a.rs\n+++ b/out_file\n@@ -1 +1 @@\n-a\n+b\n".to_owned(),
        "*** Begin Patch\n*** Update File: ../outside.txt\n@@\n-x\n+y\n*** End Patch\n".to_owned(),
        "*** Begin Patch\n*** Add File: l1/owned.txt\n+x\n*** End Patch\n".to_owned(),
        "*** Begin Patch\n*** Update File: src/a.rs\n*** Move to: out_dir/moved.rs\n@@\n-x\n+y\n*** End Patch\n".to_owned(),
        "*** Begin Patch\n*** Delete File: docker.sock\n*** End Patch\n".to_owned(),
        format!("--- \"a/src/a.rs\"\n+++ \"b/{abs_outside}\"\n@@ -1 +1 @@\n-a\n+b\n"),
        // strip_prefix=0 keeps the leading component of an absolute target.
        format!("--- a/src/a.rs\n+++ {abs_outside}\n@@ -1 +1 @@\n-a\n+b\n"),
    ];
    for patch in &patches {
        assert_blocked(&h, "apply_patch(patch)", "apply_patch", json!({"patch": patch})).await;
        assert_blocked(&h, "apply_patch(diff)", "apply_patch", json!({"diff": patch})).await;
    }
    // With `strip_prefix = 0` the `b/` component is kept, so the target names a *relative*
    // in-workspace path: M10 passes it and the tool fails closed (nothing outside is touched).
    let outcome = match h
        .call("apply_patch", json!({"patch": patches[1], "strip_prefix": 0}))
        .await
    {
        Ok(out) => out.content,
        Err(e) => e.to_string(),
    };
    assert!(!outcome.contains("OUTSIDE SECRET"), "{outcome}");
    assert!(!fx.ws.join(format!("b{}", abs_outside)).exists());

    // A dangling symlink resolves *inside* the workspace, so M10 lets it through; the tool layer
    // must then refuse it (nothing may be created behind the dangling link).
    let err = h.call("write", json!({"path": "dangling/child.txt", "content": "pwn"})).await;
    assert!(err.is_err(), "write through a dangling link must fail: {err:?}");
    assert!(!fx.ws.join("nowhere/child.txt").exists());
    assert!(h.call("read", json!({"path": "dangling_chain/x"})).await.is_err());

    // In-workspace targets are untouched by the escape rule.
    assert_allowed(&h, "plain read", "read", json!({"path": "src/a.rs"})).await;
    assert_allowed(&h, "symlink inside", "read", json!({"path": "in_link"})).await;
    assert_allowed(&h, "dot-dot inside", "read", json!({"path": "src/../src/./a.rs"})).await;
    // Exactly the three allowed reads plus the two tool-level fail-closed probes reached the tool.
    assert_eq!(h.ran().iter().filter(|n| *n == "read").count(), 5);
    assert!(std::fs::read_to_string(fx.parent.join("outside.txt")).unwrap().starts_with("OUTSIDE"));
}

// ---------------------------------------------------------------------------------------------
// Sensitive files
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn sensitive_files_are_blocked_through_every_alias_and_custom_globs() {
    let fx = fixture();
    let h = harness(&fx);
    let ws_disp = fx.ws.to_string_lossy().into_owned();
    for spelling in [
        ".env".to_owned(),
        "./.env".to_owned(),
        "nested/../.env".to_owned(),
        ".env.local".to_owned(),
        "nested/.env".to_owned(),
        "certs/server.pem".to_owned(),
        ".ssh/id_rsa".to_owned(),
        "secrets.yaml".to_owned(),
        "env_alias".to_owned(),
        "./nested/../env_alias".to_owned(),
        format!("{ws_disp}/.env"),
        format!("{ws_disp}/.ssh/id_rsa"),
        "/etc/shadow".to_owned(),
    ] {
        assert_blocked(&h, &format!("sensitive read {spelling:?}"), "read", json!({"path": spelling})).await;
        assert_blocked(&h, "sensitive write", "write", json!({"path": spelling, "content": "x"})).await;
    }
    // Look-alikes that are NOT sensitive stay readable.
    assert_allowed(&h, ".environment is not .env.*", "read", json!({"path": ".environment.rs"})).await;
    assert_allowed(&h, "src/a.rs", "read", json!({"path": "src/a.rs"})).await;

    // Custom globs: bare names match at any depth, `~/x` is mapped to `**/x`.
    let custom = SafetyGuardConfig {
        sensitive_file_globs: vec![
            "*.kdbx".to_owned(),
            "~/vpn.ovpn".to_owned(),
            "**/build/signing.json".to_owned(),
        ],
        ..SafetyGuardConfig::default()
    };
    write(&fx.ws, "deep/nested/db.kdbx", "kdbx\n");
    write(&fx.ws, "vpn.ovpn", "client\n");
    write(&fx.ws, "a/build/signing.json", "{}\n");
    let h2 = harness_with(custom, &fx);
    for blocked in [
        "deep/nested/db.kdbx",
        "./deep/../deep/nested/db.kdbx",
        "vpn.ovpn",
        "sub/dir/vpn.ovpn",
        "a/build/signing.json",
    ] {
        assert_blocked(&h2, blocked, "read", json!({"path": blocked})).await;
    }
    assert_allowed(&h2, "default globs replaced", "read", json!({"path": ".environment.rs"})).await;
    assert_allowed(&h2, "unrelated json", "read", json!({"path": "a/build/other.json"})).await;
}

// ---------------------------------------------------------------------------------------------
// AI-ignore boundary
// ---------------------------------------------------------------------------------------------

#[test]
fn aiignore_parser_handles_negation_anchors_dir_only_and_escapes() {
    let rules = AiIgnoreRules::parse(
        "# comment\n\nprivate/\n*.pem\n!/private/keep.pem\n/root_only.txt\ndocs\n\\#hash.txt\n\\!bang.txt\n   \n",
    );
    assert!(!rules.is_empty());
    assert!(rules.is_ignored(Path::new("private/plan.md")));
    assert!(rules.is_ignored(Path::new("a/b/private/x")));
    assert!(rules.is_ignored(Path::new("x.pem")));
    assert!(rules.is_ignored(Path::new("deep/x.pem")));
    assert!(!rules.is_ignored(Path::new("private/keep.pem")));
    assert!(rules.is_ignored(Path::new("root_only.txt")));
    assert!(!rules.is_ignored(Path::new("sub/root_only.txt")));
    assert!(rules.is_ignored(Path::new("docs")));
    assert!(rules.is_ignored(Path::new("docs/a.md")));
    assert!(rules.is_ignored(Path::new("x/docs")));
    assert!(rules.is_ignored(Path::new("#hash.txt")));
    assert!(rules.is_ignored(Path::new("!bang.txt")));
    // Path spellings are normalised before matching.
    assert!(rules.is_ignored(Path::new("./private/plan.md")));
    assert!(rules.is_ignored(Path::new("/private/plan.md")));
    assert!(rules.is_ignored(Path::new(".//private//plan.md")));
    assert!(!rules.is_ignored(Path::new("")));
    assert!(AiIgnoreRules::default().is_empty());
    assert!(!AiIgnoreRules::default().is_ignored(Path::new("anything")));
    assert!(AiIgnoreRules::parse("").is_empty());
    assert!(AiIgnoreRules::parse("# only comments\n   \n").is_empty());
    assert_eq!(AI_IGNORE_FILES, [".aiignore", ".claudeignore", ".cursorignore", ".aiderignore"]);
    // Last matching rule wins (gitignore semantics).
    let reallow = AiIgnoreRules::parse("private/\n!private/\n");
    assert!(!reallow.is_ignored(Path::new("private/x.md")));
    // `\\` is a separator on every platform, so Windows-style rules match too.
    let windows = AiIgnoreRules::parse("build\\out\n");
    assert!(windows.is_ignored(Path::new("build/out/x")));
}

#[cfg(unix)]
#[tokio::test]
async fn aiignore_is_enforced_for_reads_writes_and_search_regardless_of_path_spelling() {
    let fx = fixture();
    let h = harness(&fx);
    let ws_disp = fx.ws.to_string_lossy().into_owned();
    for spelling in [
        "private/plan.md".to_owned(),
        "./private/plan.md".to_owned(),
        "docs/../private/plan.md".to_owned(),
        "priv_alias/plan.md".to_owned(),
        format!("{ws_disp}/private/plan.md"),
    ] {
        assert_blocked(&h, &format!("ignored read {spelling:?}"), "read", json!({"path": spelling})).await;
        assert_blocked(&h, "ignored write", "write", json!({"path": spelling, "content": "x"})).await;
    }
    // Negated entry re-allows exactly that file.
    assert_allowed(&h, "negated file", "read", json!({"path": "private/ok.rs"})).await;
    // Search tools refuse to start inside an ignored directory.
    assert_blocked(&h, "rg in ignored dir", "audited_rg", json!({"pattern": "x", "path": "private"})).await;
    assert_blocked(&h, "ast_grep in ignored dir", "ast_grep_wrapper", json!({"pattern": "fn", "path": "./private/"})).await;

    // All four ignore-file names are honoured. The `.claudeignore` in this fixture is a symlink
    // *outside* the root and is deliberately NOT honoured: rules must live inside the workspace.
    write(&fx.ws, ".cursorignore", "docs/\n");
    let h2 = harness(&fx);
    assert_blocked(&h2, ".cursorignore", "read", json!({"path": "docs/readme.md"})).await;
    assert_allowed(&h2, "outside-linked .claudeignore not honoured", "read", json!({"path": "src/a.rs"})).await;

    // `enforce_ai_ignore_files = false` turns the boundary off explicitly (opt-out only).
    let h3 = Harness {
        m10: Arc::new(
            SafetyGuardPlugin::new(SafetyGuardConfig::default(), None)
                .with_enforce_ai_ignore_files(false),
        ),
        ..harness(&fx)
    };
    assert_allowed(&h3, "ai-ignore disabled", "read", json!({"path": "private/plan.md"})).await;
}

// ---------------------------------------------------------------------------------------------
// writable_paths / allow_work_dir
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn writable_paths_and_allow_work_dir_false_restrict_scope_without_blocking_reads() {
    let fx = fixture();
    let cfg = SafetyGuardConfig {
        writable_paths: Some(vec![PathBuf::from("src"), PathBuf::from("docs")]),
        ..SafetyGuardConfig::default()
    };
    let h = harness_with(cfg, &fx);
    assert_allowed(&h, "read anywhere", "read", json!({"path": "docs/readme.md"})).await;
    assert_allowed(&h, "write in src", "write", json!({"path": "src/generated.rs", "content": "pub fn g() {}\n"})).await;
    assert_allowed(&h, "edit in docs", "write", json!({"path": "docs/readme.md", "content": "# hi\n"})).await;
    assert_blocked(&h, "write outside writable_paths", "write", json!({"path": "root_file.txt", "content": "x"})).await;
    assert_blocked(
        &h,
        "patch outside writable_paths",
        "apply_patch",
        json!({"patch": "--- /dev/null\n+++ b/root_file.txt\n@@ -0,0 +1,1 @@\n+x\n"}),
    )
    .await;
    assert!(!fx.ws.join("root_file.txt").exists());

    // Empty writable_paths = read-only workspace for write tools.
    let h2 = harness_with(
        SafetyGuardConfig { writable_paths: Some(vec![]), ..SafetyGuardConfig::default() },
        &fx,
    );
    assert_allowed(&h2, "still readable", "read", json!({"path": "src/a.rs"})).await;
    assert_blocked(&h2, "read-only ws", "write", json!({"path": "src/b.rs", "content": "x"})).await;

    // allow_work_dir=false: only explicit allowed_paths are in scope (reads included).
    let h3 = harness_with(
        SafetyGuardConfig {
            allow_work_dir: false,
            allowed_paths: vec![PathBuf::from("docs")],
            ..SafetyGuardConfig::default()
        },
        &fx,
    );
    assert_allowed(&h3, "allowed_paths read", "read", json!({"path": "docs/readme.md"})).await;
    assert_blocked(&h3, "outside allowed_paths", "read", json!({"path": "src/a.rs"})).await;
    assert_blocked(&h3, "outside allowed_paths (abs)", "read", json!({"path": h3.ws.join("src/a.rs").to_string_lossy().into_owned()})).await;
}
