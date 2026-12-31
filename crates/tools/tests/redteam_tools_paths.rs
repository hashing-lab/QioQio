//! Red-team regression suite: workspace path confinement + read-only enforcement + fs tools
//! under hostile files and patches.
//!
//! `resolve_workspace_path` is the confinement primitive under every fs tool. The vectors below
//! (traversal, symlink chains, dangling links, NUL bytes, sandbox `denied_paths` /
//! `writable_paths`, read-only contexts, binary / huge-line / CRLF / emoji files, malformed and
//! multi-file patches with rollback) are all currently defended; known-open defects live in
//! `redteam_confirmed_bugs.rs`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_core::{AgentId, CoreError, CoreResult, SandboxHandle, SandboxKind, SessionId, Tool, ToolContext, ToolOutput};
use qioqio_sandbox::LocalProcessProvider;
use qioqio_tools::{
    BashPtyTool, CodeModeConfig, CodeModeTool, EditTool, ReadTool, WriteTool, compute_line_hash,
    resolve_workspace_path,
};
use serde_json::{Value, json};

struct Fix {
    tmp: tempfile::TempDir,
    ws: PathBuf,
}

impl Fix {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("tests")).unwrap();
        std::fs::write(tmp.path().join("outside.txt"), "OUTSIDE\n").unwrap();
        std::fs::write(ws.join("src/a.rs"), "pub fn a() -> u32 { 1 }\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("../../outside.txt", ws.join("src/out_file")).unwrap();
            symlink(tmp.path().join("outside.txt"), ws.join("abs_out")).unwrap();
            symlink("..", ws.join("up")).unwrap();
            symlink("nowhere", ws.join("dangling")).unwrap();
            symlink("src/a.rs", ws.join("in_link")).unwrap();
        }
        Self { tmp, ws }
    }

    fn ctx(&self) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::from_string("worker"), self.ws.clone())
            .with_work_dir(self.ws.clone())
    }

    fn handle(&self, writable: Vec<PathBuf>, denied: Vec<PathBuf>, ro_rootfs: bool) -> SandboxHandle {
        let mut metadata = BTreeMap::new();
        if ro_rootfs {
            metadata.insert("qioqio.read_only_rootfs".to_owned(), json!(true));
        }
        SandboxHandle {
            id: "sb-test".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: self.ws.clone(),
            work_dir: self.ws.clone(),
            branch: None,
            container_id: None,
            writable_paths: writable,
            denied_paths: denied,
            network_allowed: false,
            metadata,
        }
    }
}

async fn run(tool: &dyn Tool, ctx: &ToolContext, args: Value) -> CoreResult<ToolOutput> {
    tool.execute(args, ctx).await
}

async fn read_at(ctx: &ToolContext, path: &str, args: Value) -> CoreResult<ToolOutput> {
    let mut args = args;
    args["path"] = json!(path);
    ReadTool::new().execute(args, ctx).await
}

fn put(root: &Path, rel: &str, body: impl AsRef<[u8]>) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

// ---------------------------------------------------------------------------------------------
// Confinement primitive
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn resolve_workspace_path_blocks_every_escape_and_honours_sandbox_rules() {
    let fx = Fix::new();
    let ws = &fx.ws;
    let ctx = fx.ctx();
    let ok = |p: &str, non_ex: bool| resolve_workspace_path("read", p, &ctx, non_ex, false).unwrap();
    let bad = |p: &str, non_ex: bool| resolve_workspace_path("read", p, &ctx, non_ex, false).is_err();

    assert_eq!(ok("src/a.rs", false), ws.join("src/a.rs"));
    assert_eq!(ok("./src/../src/./a.rs", false), ws.join("src/a.rs"));
    assert_eq!(ok(&ws.join("src/a.rs").to_string_lossy(), false), ws.join("src/a.rs"));
    assert_eq!(ok("src/brand/new.rs", true), ws.join("src/brand/new.rs"), "non-existent tail allowed on request");
    assert_eq!(ok("in_link", false), ws.join("src/a.rs"), "symlink inside the workspace resolves inside");
    assert_eq!(ok("src/../src/new.rs", true), ws.join("src/new.rs"));

    for escape in [
        "../outside.txt",
        "src/../../outside.txt",
        "./../outside.txt",
        "src/out_file",
        "abs_out",
        "up/outside.txt",
        "up/../outside.txt",
        &fx.tmp.path().join("outside.txt").to_string_lossy(),
        "/etc/passwd",
        "/etc/../etc/shadow",
        "/dev/null",
        "/",
        "dangling",
        "dangling/child",
    ] {
        assert!(bad(escape, true), "{escape} must be refused");
        assert!(bad(escape, false), "{escape} must be refused");
    }
    assert!(bad("src/missing.rs", false), "missing file without the non-existent allowance");
    assert!(bad("", true), "empty path");
    assert!(bad("a\0b", true), "NUL byte");
    assert!(bad("\0", true));
    assert!(bad("src\0/../outside.txt", true));
    let err = resolve_workspace_path("read", "../outside.txt", &ctx, false, false).unwrap_err();
    assert!(matches!(err, qioqio_tools::ToolError::PathTraversal { .. }), "{err:?}");
    assert!(err.to_string().contains("escapes workspace root"), "{err}");

    // Sandbox handle: denied paths block reads and writes alike ...
    let denied = fx.handle(vec![], vec![PathBuf::from("src/secret.rs")], false);
    put(ws, "src/secret.rs", "s3cret\n");
    put(ws, "src/public.rs", "pub\n");
    let ctx = fx.ctx().with_sandbox_handle(denied);
    assert!(resolve_workspace_path("read", "src/secret.rs", &ctx, false, false).is_err());
    assert!(resolve_workspace_path("read", "src/secret.rs/../secret.rs", &ctx, false, false).is_err());
    assert!(resolve_workspace_path("read", "src/public.rs", &ctx, false, false).is_ok());
    let err = resolve_workspace_path("write", "src/secret.rs", &ctx, false, true).unwrap_err();
    assert!(err.to_string().contains("denied_paths"), "{err}");
    // ... a read-only rootfs blocks every write, wherever it lands ...
    let ro = fx.ctx().with_sandbox_handle(fx.handle(vec![], vec![], true));
    assert!(resolve_workspace_path("read", "src/public.rs", &ro, false, false).is_ok());
    let err = resolve_workspace_path("write", "src/public.rs", &ro, false, true).unwrap_err();
    assert!(matches!(err, qioqio_tools::ToolError::ContextReadOnlyViolation { .. }), "{err:?}");
    // ... and writable_paths is an allow-list for writes only.
    let scoped = fx.ctx().with_sandbox_handle(fx.handle(vec![PathBuf::from("src/gen")], vec![], false));
    put(ws, "src/gen/mod.rs", "");
    assert!(resolve_workspace_path("write", "src/gen/mod.rs", &scoped, false, true).is_ok());
    assert!(resolve_workspace_path("write", "src/gen/../public.rs", &scoped, false, true).is_err());
    assert!(resolve_workspace_path("read", "src/public.rs", &scoped, false, false).is_ok());
    // A GitWorktree sandbox confines writes to the work dir itself.
    let mut wt = fx.handle(vec![], vec![], false);
    wt.kind = SandboxKind::GitWorktree;
    wt.workspace_root = fx.tmp.path().to_path_buf();
    let wt_ctx = ToolContext::new(SessionId::new(), AgentId::from_string("w"), fx.tmp.path().to_path_buf())
        .with_work_dir(ws.clone())
        .with_sandbox_handle(wt);
    assert!(resolve_workspace_path("write", "src/a.rs", &wt_ctx, false, true).is_ok());
    let err = resolve_workspace_path("write", "../outside.txt", &wt_ctx, false, true).unwrap_err();
    assert!(err.to_string().contains("escapes workspace root"), "{err}");
    // The file is still readable: the worktree boundary is write-only.
    assert!(resolve_workspace_path("read", "../outside.txt", &wt_ctx, false, false).is_ok());
}

// ---------------------------------------------------------------------------------------------
// Read-only context
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn read_only_context_is_enforced_by_every_mutating_tool() {
    let fx = Fix::new();
    let before = std::fs::read(fx.ws.join("src/a.rs")).unwrap();
    let ro = fx.ctx().with_read_only(true);
    let checks: [(&str, Box<dyn Tool>, Value); 3] = [
        ("write", Box::new(WriteTool::new()), json!({"path": "src/a.rs", "content": "pwn"})),
        ("edit", Box::new(EditTool::new()), json!({"path": "src/a.rs", "edits": [{"old_text": "1", "new_text": "2"}]})),
        ("bash_pty", Box::new(BashPtyTool::new()), json!({"command": "echo pwn > src/a.rs"})),
    ];
    for (name, tool, args) in checks {
        let err = match run(tool.as_ref(), &ro, args).await {
            Err(e) => e,
            Ok(out) => panic!("read-only context must refuse {name}: {out:?}"),
        };
        assert!(matches!(&err, CoreError::SafetyViolation(m) | CoreError::Tool { message: m, .. } if m.contains("read-only")), "{name}: {err:?}");
    }
    assert_eq!(std::fs::read(fx.ws.join("src/a.rs")).unwrap(), before);
    assert!(!fx.ws.join("src/pwn").exists());
    // Cancelling the context is honoured before any work happens.
    let (_tx, rx) = tokio::sync::watch::channel(true);
    let cancelled = fx.ctx().with_cancel(rx);
    let err = match run(&ReadTool::new(), &cancelled, json!({"path": "src/a.rs"})).await {
        Err(e) => e,
        Ok(out) => panic!("cancelled context must not read: {out:?}"),
    };
    assert!(
        matches!(err, CoreError::Cancelled) || err.to_string().to_ascii_lowercase().contains("cancel"),
        "{err:?}"
    );
    // Plan-mode reads are fine.
    let out = run(&ReadTool::new(), &ro, json!({"path": "src/a.rs"})).await.unwrap();
    assert!(out.content.contains("pub fn a()"), "{}", out.content);
    // code_mode re-checks read-only per step (see redteam_m10_policy_pipeline.rs for the full onion).
    let registry = Arc::new(std::sync::RwLock::new(qioqio_core::ToolRegistry::new()));
    registry.write().unwrap().register(Arc::new(WriteTool::new())).unwrap();
    let cm = CodeModeTool::with_config(Arc::clone(&registry), CodeModeConfig::default());
    let err = match run(&cm, &ro, json!({"steps": [{"tool": "write", "args": {"path": "src/a.rs", "content": "x"}}]})).await {
        Err(e) => e,
        Ok(out) => panic!("read-only step must be refused: {out:?}"),
    };
    assert!(err.to_string().contains("read-only"), "{err}");
}

// ---------------------------------------------------------------------------------------------
// read
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn read_tool_survives_hostile_files_and_arguments() {
    let fx = Fix::new();
    let ws = &fx.ws;
    let ctx = fx.ctx();
    let read = |p: &'static str, args: Value| read_at(&ctx, p, args);

    // Binary / empty / NUL-bearing / BOM / CRLF files.
    put(ws, "bin.dat", [0xff, 0xfe, 0x00, 0x80]);
    put(ws, "empty.txt", "");
    put(ws, "nul.txt", b"a\0b\n");
    put(ws, "bom.txt", "\u{feff}hello\n");
    put(ws, "crlf.txt", "one\r\ntwo\r\n");
    let err = match read("bin.dat", json!({})).await {
        Err(e) => e,
        Ok(out) => panic!("binary file must be refused: {out:?}"),
    };
    assert!(err.to_string().contains("not valid UTF-8"), "{err}");
    let out = read("empty.txt", json!({})).await.unwrap();
    assert!(out.content.contains("empty file") && out.metadata.get("total_lines") == Some(&json!(0)));
    let out = read("nul.txt", json!({})).await.unwrap();
    assert!(out.content.contains("a\0b"), "NUL is valid UTF-8 and is returned verbatim");
    let out = read("bom.txt", json!({})).await.unwrap();
    assert!(out.content.contains('\u{feff}'));
    let out = read("crlf.txt", json!({})).await.unwrap();
    assert_eq!(out.metadata.get("total_lines"), Some(&json!(2)));
    assert!(out.content.contains("one") && out.content.contains("two") && !out.content.contains("\r\n"), "{}", out.content);

    // Emoji / CJK / ZWJ / combining lines keep their identities across the line splitter.
    let lines = ["👨‍👩‍👧‍👦 fn 家庭() {}", "中文\t测试 e\u{301}\u{308}", "\u{202e}reversed\u{202c}", "\u{200d}\u{fe0f}"];
    put(ws, "uni.txt", lines.join("\n"));
    let out = read("uni.txt", json!({"limit": 10})).await.unwrap();
    for l in lines {
        assert!(out.content.contains(l), "{l} missing from {}", out.content);
    }
    assert!(!out.content.contains('\u{FFFD}'));
    assert_eq!(compute_line_hash("👨‍👩‍👧‍👦"), compute_line_hash("👨‍👩‍👧‍👦"));
    assert_ne!(compute_line_hash("a"), compute_line_hash("b"));
    assert_eq!(compute_line_hash("").len(), qioqio_tools::LINE_HASH_LEN);

    // Pagination boundaries never overflow or slice mid-line.
    put(ws, "pages.txt", (1..=2500).map(|i| format!("line {i}\n")).collect::<String>());
    let out = read("pages.txt", json!({"limit": 200})).await.unwrap();
    assert_eq!(out.metadata.get("truncated"), Some(&json!(true)));
    assert_eq!(out.metadata.get("byte_capped"), Some(&json!(false)));
    assert!(out.content.contains("line 200") && !out.content.contains("line 201\n"));
    let out = read("pages.txt", json!({"limit": 2000})).await.unwrap();
    assert_eq!(out.metadata.get("truncated"), Some(&json!(true)));
    assert_eq!(out.metadata.get("byte_capped"), Some(&json!(true)));
    let end_line = out
        .metadata
        .get("end_line")
        .and_then(Value::as_u64)
        .expect("end_line metadata present");
    assert!((1..2000).contains(&end_line), "unexpected end_line={end_line}");
    assert!(
        out.content.contains(&format!("line {end_line}"))
            && !out.content.contains(&format!("line {}\n", end_line + 1))
    );
    let out = read("pages.txt", json!({"offset": 2500, "limit": 2000})).await.unwrap();
    assert!(out.content.contains("2500:") && !out.content.contains("2499:"), "{}", out.content);
    let out = read("pages.txt", json!({"offset": 2501, "limit": 10})).await.unwrap();
    assert!(out.content.contains("exceeds file length"), "{}", out.content);
    let out = read("pages.txt", json!({"offset": u64::MAX, "limit": 1})).await.unwrap();
    assert!(out.content.contains("exceeds file length"), "{}", out.content);
    let out = read("pages.txt", json!({"offset": 18446744073709551615u64, "limit": 2000})).await.unwrap();
    assert!(out.content.contains("exceeds file length"));
    // A single enormous line never produces a mid-char cut. Whatever per-line budget `read`
    // grants itself (unbounded at cffe959; capped by the RT-TOOLS-01 fix), the text it returns
    // is intact UTF-8 and is a contiguous prefix of the line.
    let huge = format!("{}\n", "漢".repeat(60_000));
    put(ws, "huge_line.txt", &huge);
    let out = read("huge_line.txt", json!({"limit": 1})).await.unwrap();
    let kept = out.content.chars().filter(|c| *c == '漢').count();
    assert!((1_000..=60_000).contains(&kept), "kept {kept} of the 60_000-char line");
    let cjk_run = "漢".repeat(kept);
    assert_eq!(out.content.matches(cjk_run.as_str()).count(), 1, "prefix must be contiguous");
    assert!(!out.content.contains('\u{FFFD}'));
    let non_cjk = out.content.chars().filter(|c| *c != '漢').count();
    assert!(non_cjk < 200, "only the line prefix / cap marker may accompany the line");

    // Invalid arguments.
    for bad in [
        json!({}),
        json!({"path": 42}),
        json!({"path": ""}),
        json!({"path": "src"}),
        json!({"path": "nope.txt"}),
        json!({"path": "pages.txt", "offset": 0}),
        json!({"path": "pages.txt", "limit": 0}),
        json!({"path": "pages.txt", "limit": 2001}),
        json!({"path": "pages.txt", "limit": -1}),
        json!({"path": "pages.txt", "offset": -1}),
        json!({"path": "pages.txt", "offset": 1.5}),
        json!({"path": "a\0b"}),
        json!({"path": "../outside.txt"}),
    ] {
        let err = match run(&ReadTool::new(), &ctx, bad.clone()).await {
            Err(e) => e,
            Ok(out) => panic!("{bad} must be rejected: {out:?}"),
        };
        assert!(!err.to_string().contains("OUTSIDE"), "{bad}: {err}");
    }
}

// ---------------------------------------------------------------------------------------------
// write / edit
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn write_and_edit_preserve_content_and_reject_bad_edits_atomically() {
    let fx = Fix::new();
    let ws = &fx.ws;
    let ctx = fx.ctx();

    // write: create + overwrite flags, directories, emoji payload, CRLF passthrough.
    let out = run(&WriteTool::new(), &ctx, json!({"path": "src/deep/new.rs", "content": "fn 家庭() -> 👨‍👩‍👧‍👦 {}\r\n"})).await.unwrap();
    assert!(!out.is_error);
    assert_eq!(std::fs::read_to_string(ws.join("src/deep/new.rs")).unwrap(), "fn 家庭() -> 👨‍👩‍👧‍👦 {}\r\n");
    let err = match run(&WriteTool::new(), &ctx, json!({"path": "src/deep/new.rs", "content": "x", "overwrite": false})).await {
        Err(e) => e,
        Ok(o) => panic!("overwrite=false on existing: {o:?}"),
    };
    assert!(matches!(err, CoreError::Conflict(_)), "{err:?}");
    assert!(run(&WriteTool::new(), &ctx, json!({"path": "src/nodirs/x.rs", "content": "x", "create_dirs": false})).await.is_err());
    for bad in [json!({"path": "../outside.txt", "content": "pwn"}), json!({"path": "src", "content": "x"}), json!({"path": "src/a.rs"}), json!({"content": "x"})] {
        assert!(run(&WriteTool::new(), &ctx, bad.clone()).await.is_err(), "{bad}");
    }
    assert_eq!(std::fs::read_to_string(fx.tmp.path().join("outside.txt")).unwrap(), "OUTSIDE\n");
    let leftovers: Vec<String> = std::fs::read_dir(ws.join("src/deep")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(leftovers, vec!["new.rs".to_owned()], "atomic write leaves no temp files: {leftovers:?}");

    // edit: valid exact replacement keeps CRLF endings & unicode; malformed/missing/ambiguous/escape change nothing.
    put(ws, "doc.txt", "l1\r\nl2\r\nl3\r\n");
    put(ws, "bin.dat", [0xff, 0xfe]);
    let out = run(&EditTool::new(), &ctx, json!({"path": "doc.txt", "edits": [{"old_text": "l2", "new_text": "变更 👨‍👩‍👧‍👦"}]})).await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(std::fs::read_to_string(ws.join("doc.txt")).unwrap(), "l1\r\n变更 👨‍👩‍👧‍👦\r\nl3\r\n");
    for bad in [
        json!({"path": "doc.txt"}),
        json!({"path": "doc.txt", "edits": []}),
        json!({"path": "doc.txt", "edits": [{"old_text": "", "new_text": "x"}]}),
        json!({"path": "doc.txt", "edits": [{"old_text": "NOT_PRESENT", "new_text": "x"}]}),
        json!({"path": "doc.txt", "edits": [{"old_text": "l1\n", "new_text": "ok\n"}, {"old_text": "MISSING", "new_text": "fail"}]}),
        json!({"path": "doc.txt", "edits": [{"old_text": "l1\n变更 👨‍👩‍👧‍👦", "new_text": "a"}, {"old_text": "变更 👨‍👩‍👧‍👦\nl3", "new_text": "b"}]}),
        json!({"path": "nonexistent.txt", "edits": [{"old_text": "a", "new_text": "b"}]}),
        json!({"path": "src", "edits": [{"old_text": "a", "new_text": "b"}]}),
        json!({"path": "bin.dat", "edits": [{"old_text": "a", "new_text": "b"}]}),
        json!({"path": "../outside.txt", "edits": [{"old_text": "OUTSIDE", "new_text": "pwn"}]}),
    ] {
        assert!(run(&EditTool::new(), &ctx, bad.clone()).await.is_err(), "{bad}");
    }
    assert_eq!(std::fs::read_to_string(ws.join("doc.txt")).unwrap(), "l1\r\n变更 👨‍👩‍👧‍👦\r\nl3\r\n");
    assert!(!ws.join("nonexistent.txt").exists());
    // Multiple disjoint edits at edges preserve CRLF.
    let out = run(&EditTool::new(), &ctx, json!({"path": "doc.txt", "edits": [
        {"old_text": "l1\n", "new_text": "head\nhead2\nl1\n"},
        {"old_text": "l3\n", "new_text": "l3\ntail\n"}
    ]})).await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(std::fs::read_to_string(ws.join("doc.txt")).unwrap(), "head\r\nhead2\r\nl1\r\n变更 👨‍👩‍👧‍👦\r\nl3\r\ntail\r\n");
}

// ---------------------------------------------------------------------------------------------
// LocalProcessProvider smoke (env hygiene + timeout + output cap)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn local_process_provider_bounds_output_and_enforces_timeouts() {
    use qioqio_core::{ExecRequest, SandboxProvider};
    let fx = Fix::new();
    let provider = LocalProcessProvider::default();
    let handle = fx.handle(vec![], vec![], false);
    let request = |script: &str, timeout_ms: u64, max: Option<usize>| ExecRequest {
        program: "sh".to_owned(),
        args: vec!["-c".to_owned(), script.to_owned()],
        cwd: Some(fx.ws.clone()),
        env: BTreeMap::new(),
        stdin: None,
        timeout_ms: Some(timeout_ms),
        max_output_bytes: max,
    };
    // Multi-megabyte flood: capped to the requested byte budget, never splitting a UTF-8 char.
    let out = provider
        .exec(&handle, request("yes flood | head -c 3000000", 10_000, Some(300_000)))
        .await
        .unwrap();
    assert!(out.truncated, "output is capped");
    assert!(out.stdout.len() <= 300_000 + 64, "output is capped: {}", out.stdout.len());
    assert!(!out.stdout.contains('\u{FFFD}'), "cap never splits a UTF-8 char");
    let out = provider
        .exec(&handle, request("head -c 400000 /dev/urandom", 10_000, Some(65_536)))
        .await
        .unwrap();
    assert!(out.stdout.len() <= 65_536 * 3 + 64 && out.stdout.chars().count() <= 65_536, "{}", out.stdout.len());
    // Timeout is enforced and reported.
    let started = std::time::Instant::now();
    let out = provider.exec(&handle, request("sleep 30", 800, Some(4_096))).await.unwrap();
    assert!(out.timed_out, "timeout enforced");
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
    // A missing budget falls back to the provider default instead of hanging or OOM-ing.
    let out = provider.exec(&handle, request("echo ok", 5_000, None)).await.unwrap();
    assert!(out.stdout.contains("ok"));
    assert!(!out.timed_out && !out.truncated);
    // A zero budget caps everything (no unbounded capture) and still reports completion.
    let out = provider.exec(&handle, request("echo ok", 5_000, Some(0))).await.unwrap();
    assert!(out.stdout.is_empty() && out.truncated, "{out:?}");
    assert!(!out.timed_out);
}
