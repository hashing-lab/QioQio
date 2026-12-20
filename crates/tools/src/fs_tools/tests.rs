use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use qioqio_core::{AgentId, SandboxHandle, SandboxKind, SessionId, Tool, ToolContext};
use serde_json::json;
use std::os::unix::fs::symlink;
use tempfile::tempdir;

fn test_ctx(root: &Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
}

#[tokio::test]
async fn read_and_edit_roundtrip_multi_disjoint_and_atomic_conflict() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("sample.txt");
    fs::write(&file_path, "alpha\nbeta\ngamma\ndelta\n").unwrap();

    let ctx = test_ctx(dir.path());
    let read_out = ReadTool::new()
        .execute(json!({"path": "sample.txt", "offset": 2, "limit": 2}), &ctx)
        .await
        .unwrap();
    assert!(!read_out.is_error);
    let h_beta = compute_line_hash("beta");
    let h_gamma = compute_line_hash("gamma");
    assert!(read_out.content.contains(&format!("2:{h_beta}| beta")));
    assert!(read_out.content.contains(&format!("3:{h_gamma}| gamma")));
    assert!(read_out.content.contains("[truncated: showing lines 2..3 of 4]"));

    // Multiple disjoint edits matched against the original file in a single call
    let edit_out = EditTool::new()
        .execute(
            json!({
                "path": "sample.txt",
                "edits": [
                    { "old_text": "alpha\n", "new_text": "header\nalpha\n" },
                    { "old_text": "beta\ngamma", "new_text": "BETA\nGAMMA" },
                    { "old_text": "delta\n", "new_text": "delta\nfooter\n" }
                ]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!edit_out.is_error);
    assert_eq!(edit_out.metadata["edits_applied"], json!(3));
    assert_eq!(
        fs::read_to_string(&file_path).unwrap(),
        "header\nalpha\nBETA\nGAMMA\ndelta\nfooter\n"
    );

    // Missing match in second edit must fail atomically with ZERO disk mutation
    let before = fs::read_to_string(&file_path).unwrap();
    let err = EditTool::new()
        .execute(
            json!({
                "path": "sample.txt",
                "edits": [
                    { "old_text": "header\n", "new_text": "" },
                    { "old_text": "NONEXISTENT_LINE", "new_text": "oops" }
                ]
            }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, qioqio_core::CoreError::Conflict(_)));
    assert_eq!(fs::read_to_string(&file_path).unwrap(), before);

    // Cannot create non-existent files
    let missing_err = EditTool::new()
        .execute(
            json!({
                "path": "does_not_exist.txt",
                "edits": [{ "old_text": "a", "new_text": "b" }]
            }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        missing_err,
        qioqio_core::CoreError::NotFound(_) | qioqio_core::CoreError::Tool { .. }
    ));
    assert!(!dir.path().join("does_not_exist.txt").exists());
}

#[tokio::test]
async fn edit_rejects_ambiguous_and_overlapping_edits_without_mutation() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("overlap.txt");
    fs::write(&file, "dup\nl1\nl2\nl3\ndup\n").unwrap();
    let ctx = test_ctx(dir.path());

    // Ambiguous match (>1 occurrence) rejected
    let ambig = EditTool::new()
        .execute(
            json!({
                "path": "overlap.txt",
                "edits": [{ "old_text": "dup", "new_text": "UNIQUE" }]
            }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(ambig, qioqio_core::CoreError::Conflict(_)));
    assert_eq!(fs::read_to_string(&file).unwrap(), "dup\nl1\nl2\nl3\ndup\n");

    // Overlapping spans rejected
    let overlap = EditTool::new()
        .execute(
            json!({
                "path": "overlap.txt",
                "edits": [
                    { "old_text": "l1\nl2", "new_text": "x" },
                    { "old_text": "l2\nl3", "new_text": "y" }
                ]
            }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(overlap, qioqio_core::CoreError::Conflict(_)));
    assert_eq!(fs::read_to_string(&file).unwrap(), "dup\nl1\nl2\nl3\ndup\n");

    // Alias tolerance (oldText/newText and flat single-edit)
    let ok = EditTool::new()
        .execute(
            json!({
                "path": "overlap.txt",
                "edits": [{ "oldText": "l1\nl2", "newText": "L1\nL2" }]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!ok.is_error);
    assert_eq!(fs::read_to_string(&file).unwrap(), "dup\nL1\nL2\nl3\ndup\n");
}

#[tokio::test]
async fn write_tool_atomic_create_overwrite_and_readonly() {
    let dir = tempdir().unwrap();
    let ctx = test_ctx(dir.path());
    let tool = WriteTool::new();

    let res = tool
        .execute(
            json!({
                "path": "nested/dir/hello.txt",
                "content": "world\n"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!res.is_error);
    assert_eq!(res.metadata["created"], json!(true));
    assert_eq!(
        fs::read_to_string(dir.path().join("nested/dir/hello.txt")).unwrap(),
        "world\n"
    );

    let err_no_overwrite = tool
        .execute(
            json!({
                "path": "nested/dir/hello.txt",
                "content": "new",
                "overwrite": false
            }),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(err_no_overwrite, qioqio_core::CoreError::Conflict(_)));

    let ro_ctx = ctx.with_read_only(true);
    let ro_err = tool
        .execute(json!({"path": "a.txt", "content": "x"}), &ro_ctx)
        .await
        .unwrap_err();
    assert!(matches!(ro_err, qioqio_core::CoreError::SafetyViolation(_)));
}

#[tokio::test]
async fn path_traversal_symlinks_dangling_and_sandbox_paths_blocked() {
    let outer = tempdir().unwrap();
    let ws = outer.path().join("ws");
    let outside = outer.path().join("outside");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "topsecret").unwrap();
    fs::write(ws.join(".env"), "KEY=1").unwrap();
    fs::write(ws.join("ok.txt"), "safe").unwrap();

    symlink(&outside, ws.join("escape_link")).unwrap();
    symlink(outside.join("nonexistent.txt"), ws.join("dangling")).unwrap();

    let mut ctx = test_ctx(&ws);
    ctx.sandbox_handle = Some(SandboxHandle {
        id: "sb1".to_owned(),
        kind: SandboxKind::Local,
        workspace_root: ws.clone(),
        work_dir: ws.clone(),
        branch: None,
        container_id: None,
        writable_paths: vec![ws.join("writable")],
        denied_paths: vec![ws.join(".env")],
        network_allowed: false,
        metadata: BTreeMap::new(),
    });

    let read = ReadTool::new();
    assert!(read.execute(json!({"path": "../outside/secret.txt"}), &ctx).await.is_err());
    assert!(read.execute(json!({"path": "escape_link/secret.txt"}), &ctx).await.is_err());
    assert!(read.execute(json!({"path": "escape_link/../outside/secret.txt"}), &ctx).await.is_err());
    assert!(read.execute(json!({"path": "ok.txt\0bad"}), &ctx).await.is_err());
    assert!(read.execute(json!({"path": ".env"}), &ctx).await.is_err());
    assert!(read.execute(json!({"path": "ok.txt"}), &ctx).await.is_ok());

    let write = WriteTool::new();
    assert!(write.execute(json!({"path": "dangling", "content": "x"}), &ctx).await.is_err());
    assert!(write.execute(json!({"path": "ok.txt", "content": "x"}), &ctx).await.is_err());
    assert!(write.execute(json!({"path": "writable/good.txt", "content": "x"}), &ctx).await.is_ok());

    let edit = EditTool::new();
    assert!(edit.execute(json!({"path": "ok.txt", "edits": [{"old_text": "safe", "new_text": "x"}]}), &ctx).await.is_err());
    assert!(edit.execute(json!({"path": "writable/good.txt", "edits": [{"old_text": "x", "new_text": "y"}]}), &ctx).await.is_ok());
}

#[tokio::test]
async fn read_and_edit_preserves_crlf_and_no_trailing_newline() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("crlf.txt");
    fs::write(&file, "alpha\r\nbeta\r\ngamma\r\ndelta\r\n").unwrap();

    let ctx = test_ctx(dir.path());
    let read_out = ReadTool::new()
        .execute(json!({"path": "crlf.txt"}), &ctx)
        .await
        .unwrap();
    assert!(!read_out.is_error);
    let h_alpha = compute_line_hash("alpha");
    let h_beta = compute_line_hash("beta");
    assert!(read_out.content.contains(&format!("1:{h_alpha}| alpha")));
    assert!(read_out.content.contains(&format!("2:{h_beta}| beta")));
    assert!(!read_out.content.contains('\r'));

    let edit_out = EditTool::new()
        .execute(
            json!({
                "path": "crlf.txt",
                "edits": [
                    { "old_text": "beta\ngamma\n", "new_text": "BETA\nBETA2\n" },
                    { "old_text": "delta\n", "new_text": "delta\nomega\nzeta\n" }
                ]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!edit_out.is_error);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "alpha\r\nBETA\r\nBETA2\r\ndelta\r\nomega\r\nzeta\r\n"
    );

    let no_nl_file = dir.path().join("crlf_no_nl.txt");
    fs::write(&no_nl_file, "one\r\ntwo\r\nthree").unwrap();

    let step1 = EditTool::new()
        .execute(
            json!({
                "path": "crlf_no_nl.txt",
                "edits": [
                    { "old_text": "two", "new_text": "TWO" },
                    { "old_text": "three", "new_text": "three\nfour" }
                ]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!step1.is_error);
    assert_eq!(
        fs::read_to_string(&no_nl_file).unwrap(),
        "one\r\nTWO\r\nthree\r\nfour"
    );

    let step2 = EditTool::new()
        .execute(
            json!({
                "path": "crlf_no_nl.txt",
                "edits": [{ "old_text": "\nfour", "new_text": "" }]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!step2.is_error);
    assert_eq!(
        fs::read_to_string(&no_nl_file).unwrap(),
        "one\r\nTWO\r\nthree"
    );
}

#[tokio::test]
async fn read_only_rootfs_with_empty_writable_paths_blocks_writes_only() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    fs::write(ws.join("existing.txt"), "hello\n").unwrap();

    let mut ctx = test_ctx(ws);
    let mut metadata = BTreeMap::new();
    metadata.insert("qioqio.read_only_rootfs".to_owned(), json!(true));
    ctx.sandbox_handle = Some(SandboxHandle {
        id: "sb-ro".to_owned(),
        kind: SandboxKind::Local,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        branch: None,
        container_id: None,
        writable_paths: Vec::new(),
        denied_paths: Vec::new(),
        network_allowed: false,
        metadata,
    });

    let read_resolved = resolve_workspace_path("read", "existing.txt", &ctx, false, false);
    assert!(read_resolved.is_ok());

    let write_err = resolve_workspace_path("write", "new.txt", &ctx, true, true).unwrap_err();
    let core_err: qioqio_core::CoreError = write_err.into();
    assert!(matches!(core_err, qioqio_core::CoreError::SafetyViolation(_)));

    let exec_err = WriteTool::new()
        .execute(json!({"path": "new.txt", "content": "nope"}), &ctx)
        .await
        .unwrap_err();
    assert!(matches!(exec_err, qioqio_core::CoreError::SafetyViolation(_)));
    assert!(!ws.join("new.txt").exists());
}

#[tokio::test]
async fn git_worktree_subpath_writable_paths_blocks_outside_and_parent_escape() {
    let dir = tempdir().unwrap();
    let ws = fs::canonicalize(dir.path()).unwrap();
    let wt = ws.join(".qioqio-worktrees/wt1");
    fs::create_dir_all(wt.join("reports")).unwrap();
    fs::create_dir_all(wt.join("src")).unwrap();

    let mut ctx = ToolContext::new(SessionId::new(), AgentId::new(), ws.clone())
        .with_work_dir(wt.clone());
    ctx.sandbox_handle = Some(SandboxHandle {
        id: "wt1".to_owned(),
        kind: SandboxKind::GitWorktree,
        workspace_root: ws.clone(),
        work_dir: wt.clone(),
        branch: Some("qioqio/wt1".to_owned()),
        container_id: None,
        writable_paths: vec![wt.join("reports")],
        denied_paths: Vec::new(),
        network_allowed: false,
        metadata: BTreeMap::new(),
    });

    assert!(resolve_workspace_path("write", "reports/out.md", &ctx, true, true).is_ok());
    assert!(resolve_workspace_path("write", "src/main.rs", &ctx, true, true).is_err());
    assert!(resolve_workspace_path("write", "../../escaped.txt", &ctx, true, true).is_err());
}

#[tokio::test]
async fn session_writable_root_allows_tmp_write_and_read_while_blocking_ungranted_dirs() {
    let ws_dir = tempdir().unwrap();
    let granted_tmp = tempdir().unwrap();
    let ungranted_other = tempdir().unwrap();
    let ws = fs::canonicalize(ws_dir.path()).unwrap();
    let granted = fs::canonicalize(granted_tmp.path()).unwrap();
    let other = fs::canonicalize(ungranted_other.path()).unwrap();

    let sid = SessionId::new();
    let ctx = ToolContext::new(sid.clone(), AgentId::new(), ws);
    let target_in_granted = granted.join("recon.sh");
    let target_in_other = other.join("nope.sh");

    assert!(
        resolve_workspace_path("write", target_in_granted.to_str().unwrap(), &ctx, true, true)
            .is_err()
    );

    crate::approved_write_scope::grant_session_writable_roots(&sid, [granted.clone()]);
    let write_ok =
        resolve_workspace_path("write", target_in_granted.to_str().unwrap(), &ctx, true, true);
    assert!(write_ok.is_ok(), "granted writable root must allow write: {write_ok:?}");
    fs::write(&target_in_granted, "#!/bin/sh\necho ok\n").unwrap();
    let read_ok =
        resolve_workspace_path("read", target_in_granted.to_str().unwrap(), &ctx, false, false);
    assert!(read_ok.is_ok(), "granted writable root must also allow read: {read_ok:?}");
    assert!(
        resolve_workspace_path("write", target_in_other.to_str().unwrap(), &ctx, true, true)
            .is_err(),
        "ungranted external directory must remain blocked"
    );
    crate::approved_write_scope::clear_session_writable_roots(&sid);
}

#[tokio::test]
async fn glob_tool_matches_recursive_scoped_hidden_truncation_and_sandbox_denies() {
    let outer = tempdir().unwrap();
    let ws = outer.path().join("ws");
    let outside = outer.path().join("outside");
    fs::create_dir_all(ws.join("src/nested")).unwrap();
    fs::create_dir_all(ws.join("target")).unwrap();
    fs::create_dir_all(ws.join(".hidden")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    fs::write(ws.join("Cargo.toml"), "[package]\n").unwrap();
    fs::write(ws.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    fs::write(ws.join("src/nested/mod.rs"), "pub fn b() {}\n").unwrap();
    fs::write(ws.join("target/generated.rs"), "// skip\n").unwrap();
    fs::write(ws.join(".hidden/secret.rs"), "// hidden\n").unwrap();
    fs::write(ws.join(".env"), "SECRET=1\n").unwrap();
    fs::write(outside.join("escape.rs"), "// outside\n").unwrap();
    symlink(&outside, ws.join("escape_dir")).unwrap();

    let mut ctx = test_ctx(&ws).with_read_only(true);
    ctx.sandbox_handle = Some(SandboxHandle {
        id: "sb-glob".to_owned(),
        kind: SandboxKind::Local,
        workspace_root: ws.clone(),
        work_dir: ws.clone(),
        branch: None,
        container_id: None,
        writable_paths: Vec::new(),
        denied_paths: vec![ws.join(".env")],
        network_allowed: false,
        metadata: BTreeMap::new(),
    });

    let glob = GlobTool::new();
    assert!(glob.spec().read_only);
    assert!(glob.is_concurrency_safe());

    // Bare pattern matches recursively while skipping target/, hidden dirs, and escaping symlinks.
    let rs = glob.execute(json!({"pattern": "*.rs"}), &ctx).await.unwrap();
    assert!(!rs.is_error);
    assert_eq!(rs.content, "src/lib.rs\nsrc/nested/mod.rs");
    assert_eq!(rs.metadata["match_count"], json!(2));
    assert_eq!(rs.metadata["truncated"], json!(false));

    // Path-scoped glob + truncation
    let trunc = glob
        .execute(json!({"pattern": "**/*.rs", "path": "src", "max_results": 1}), &ctx)
        .await
        .unwrap();
    assert!(trunc.content.starts_with("lib.rs\n[truncated: showing 1 of 2 matches]"));
    assert_eq!(trunc.metadata["truncated"], json!(true));

    // include_hidden surfaces hidden files but still hides denied .env
    let hidden = glob
        .execute(json!({"pattern": "*", "include_hidden": true}), &ctx)
        .await
        .unwrap();
    assert!(hidden.content.contains(".hidden/secret.rs"));
    assert!(!hidden.content.contains(".env"));
    assert!(!hidden.content.contains("escape.rs"));

    // Path traversal outside workspace rejected
    assert!(
        glob.execute(json!({"pattern": "*.rs", "path": "../outside"}), &ctx)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn ls_tool_lists_depth_sizes_empty_dir_and_respects_sandbox_denies() {
    let outer = tempdir().unwrap();
    let ws = outer.path().join("ws");
    let outside = outer.path().join("outside");
    fs::create_dir_all(ws.join("src/sub")).unwrap();
    fs::create_dir_all(ws.join("empty")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    fs::write(ws.join("README.md"), "hello").unwrap();
    fs::write(ws.join("src/main.rs"), "fn main() {}").unwrap();
    fs::write(ws.join("src/sub/deep.rs"), "x").unwrap();
    fs::write(ws.join(".secret"), "top").unwrap();
    fs::write(ws.join(".env"), "KEY=1").unwrap();
    symlink(&outside, ws.join("bad_link")).unwrap();

    let mut ctx = test_ctx(&ws).with_read_only(true);
    ctx.sandbox_handle = Some(SandboxHandle {
        id: "sb-ls".to_owned(),
        kind: SandboxKind::Local,
        workspace_root: ws.clone(),
        work_dir: ws.clone(),
        branch: None,
        container_id: None,
        writable_paths: Vec::new(),
        denied_paths: vec![ws.join(".env")],
        network_allowed: false,
        metadata: BTreeMap::new(),
    });

    let ls = LsTool::new();
    assert!(ls.spec().read_only);
    assert!(ls.is_concurrency_safe());

    // Default depth 1: dirs first, then files; hidden + escaping symlink omitted
    let d1 = ls.execute(json!({}), &ctx).await.unwrap();
    assert!(!d1.is_error);
    assert!(d1.content.contains("src/  [dir]"));
    assert!(d1.content.contains("empty/  [dir]"));
    assert!(d1.content.contains("README.md  (5 B)"));
    assert!(!d1.content.contains("src/main.rs"));
    assert!(!d1.content.contains(".secret"));
    assert!(!d1.content.contains(".env"));
    assert!(!d1.content.contains("bad_link"));

    // depth 2 recurses one level into src/
    let d2 = ls
        .execute(json!({"depth": 2, "include_hidden": true}), &ctx)
        .await
        .unwrap();
    assert!(d2.content.contains("src/main.rs  (12 B)"));
    assert!(d2.content.contains("src/sub/  [dir]"));
    assert!(!d2.content.contains("src/sub/deep.rs"));
    assert!(d2.content.contains(".secret  (3 B)"));
    assert!(!d2.content.contains(".env"));

    // Empty dir
    let empty = ls.execute(json!({"path": "empty"}), &ctx).await.unwrap();
    assert_eq!(empty.content, "(empty directory)");
    assert_eq!(empty.metadata["entry_count"], json!(0));

    // Path escape rejected
    assert!(ls.execute(json!({"path": "../outside"}), &ctx).await.is_err());
}

#[tokio::test]
async fn read_tool_enforces_output_byte_cap_and_large_file_early_stop() {
    let dir = tempdir().unwrap();
    let ctx = test_ctx(dir.path());

    // 1. Dense multi-line file (< 2 MiB) requesting limit=500 hits the 32 KiB output byte cap
    //    and reports exact total_lines + next_offset + self_bounded.
    let dense_path = dir.path().join("dense.txt");
    let wide_line = "x".repeat(400);
    let dense_body = (0..200)
        .map(|i| format!("{i:04}_{wide_line}\n"))
        .collect::<String>();
    fs::write(&dense_path, &dense_body).unwrap();

    let out = ReadTool::new()
        .execute(json!({"path": "dense.txt", "offset": 1, "limit": 200}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(out.metadata["truncated"], json!(true));
    assert_eq!(out.metadata["byte_capped"], json!(true));
    assert_eq!(out.metadata["exact_total_lines"], json!(true));
    assert_eq!(out.metadata["total_lines"], json!(200));
    assert_eq!(out.metadata["self_bounded"], json!(true));
    let end_line = out.metadata["end_line"].as_u64().unwrap();
    assert!(end_line < 200 && end_line >= 50, "end_line={end_line}");
    assert_eq!(out.metadata["next_offset"], json!(end_line + 1));
    assert!(
        out.content.contains(&format!("offset={}", end_line + 1)),
        "expected next-offset guidance, got: {}",
        out.content.lines().last().unwrap_or("")
    );

    // 2. Large file (> 2 MiB) stops scanning right after window + 1 lookahead line
    //    without walking the full file (`exact_total_lines == false`).
    let huge_path = dir.path().join("huge.log");
    let log_line = format!("2026-12-20 INFO payload={}\n", "a".repeat(200));
    let huge_body = log_line.repeat(12_000); // ~2.7 MiB
    assert!(huge_body.len() > 2 * 1024 * 1024);
    fs::write(&huge_path, &huge_body).unwrap();

    let huge_out = ReadTool::new()
        .execute(json!({"path": "huge.log", "offset": 1, "limit": 20}), &ctx)
        .await
        .unwrap();
    assert!(!huge_out.is_error);
    assert_eq!(huge_out.metadata["truncated"], json!(true));
    assert_eq!(huge_out.metadata["exact_total_lines"], json!(false));
    assert_eq!(huge_out.metadata["end_line"], json!(20));
    assert_eq!(huge_out.metadata["next_offset"], json!(21));
    assert!(
        huge_out.metadata["total_lines"].as_u64().unwrap() <= 21,
        "must stop early instead of walking all 12,000 lines"
    );
    assert!(huge_out.content.contains("showing lines 1..20 of >20"));
}
