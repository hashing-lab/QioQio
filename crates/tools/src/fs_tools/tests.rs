    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use qioqio_core::{Tool, ToolContext};
    use serde_json::json;
    use qioqio_core::{AgentId, SandboxHandle, SandboxKind, SessionId};
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    fn test_ctx(root: &Path) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
    }

    #[tokio::test]
    async fn read_and_hashline_edit_roundtrip_and_conflict() {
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

        // Hashline edit: replace lines 2..3, insert_before line 1, insert_after line 4
        let h_alpha = compute_line_hash("alpha");
        let h_delta = compute_line_hash("delta");
        let edit_out = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "sample.txt",
                    "edits": [
                        {
                            "start_line": 1,
                            "start_hash": h_alpha,
                            "operation": "insert_before",
                            "new_content": "header"
                        },
                        {
                            "start_line": 2,
                            "start_hash": h_beta,
                            "end_line": 3,
                            "end_hash": h_gamma,
                            "operation": "replace",
                            "new_content": "BETA\nGAMMA"
                        },
                        {
                            "start_line": 4,
                            "start_hash": h_delta,
                            "operation": "insert_after",
                            "new_content": "footer"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!edit_out.is_error);
        assert_eq!(
            fs::read_to_string(&file_path).unwrap(),
            "header\nalpha\nBETA\nGAMMA\ndelta\nfooter\n"
        );

        // Hash drift rejection must return CoreError::Conflict with ZERO disk mutation
        let before = fs::read_to_string(&file_path).unwrap();
        let err = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "sample.txt",
                    "edits": [
                        {
                            "start_line": 1,
                            "start_hash": compute_line_hash("header"),
                            "operation": "delete"
                        },
                        {
                            "start_line": 2,
                            "start_hash": "deadbe",
                            "operation": "replace",
                            "new_content": "oops"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, qioqio_core::CoreError::Conflict(_)));
        assert_eq!(fs::read_to_string(&file_path).unwrap(), before);
    }

    #[tokio::test]
    async fn hashline_edit_rejects_overlapping_ranges_without_mutation() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("overlap.txt");
        fs::write(&file, "l1\nl2\nl3\n").unwrap();
        let ctx = test_ctx(dir.path());

        let err = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "overlap.txt",
                    "edits": [
                        {
                            "start_line": 1,
                            "start_hash": compute_line_hash("l1"),
                            "end_line": 2,
                            "end_hash": compute_line_hash("l2"),
                            "operation": "replace",
                            "new_content": "x"
                        },
                        {
                            "start_line": 2,
                            "start_hash": compute_line_hash("l2"),
                            "operation": "delete"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, qioqio_core::CoreError::Conflict(_)));
        assert_eq!(fs::read_to_string(&file).unwrap(), "l1\nl2\nl3\n");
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

        // Symlink pointing outside workspace
        symlink(&outside, ws.join("escape_link")).unwrap();
        // Dangling symlink pointing outside workspace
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
        // .. escape
        assert!(read.execute(json!({"path": "../outside/secret.txt"}), &ctx).await.is_err());
        // Symlink escape
        assert!(read.execute(json!({"path": "escape_link/secret.txt"}), &ctx).await.is_err());
        // Symlink + .. escape
        assert!(read.execute(json!({"path": "escape_link/../outside/secret.txt"}), &ctx).await.is_err());
        // NUL byte
        assert!(read.execute(json!({"path": "ok.txt\0bad"}), &ctx).await.is_err());
        // Denied path
        assert!(read.execute(json!({"path": ".env"}), &ctx).await.is_err());
        // Allowed read
        assert!(read.execute(json!({"path": "ok.txt"}), &ctx).await.is_ok());

        let write = WriteTool::new();
        // Dangling symlink write blocked
        assert!(write.execute(json!({"path": "dangling", "content": "x"}), &ctx).await.is_err());
        // Outside writable_paths blocked
        assert!(write.execute(json!({"path": "ok.txt", "content": "x"}), &ctx).await.is_err());
        // Inside writable_paths allowed
        assert!(write.execute(json!({"path": "writable/good.txt", "content": "x"}), &ctx).await.is_ok());
    }

    #[tokio::test]
    async fn apply_patch_multi_file_create_delete_and_full_rollback_on_mismatch() {
        let dir = tempdir().unwrap();
        let f1 = dir.path().join("one.txt");
        let f2 = dir.path().join("two.txt");
        let f_del = dir.path().join("obsolete.txt");
        fs::write(&f1, "a\nb\nc\nd\ne\nf\n").unwrap();
        fs::write(&f2, "hello\nworld\n").unwrap();
        fs::write(&f_del, "bye\n").unwrap();

        let ctx = test_ctx(dir.path());
        let tool = ApplyPatchTool::new();

        // Failing multi-file patch: file 1 is valid, file 2 hunk mismatches -> ZERO mutation to file 1
        let bad_patch = "\
--- a/one.txt
+++ b/one.txt
@@ -1,2 +1,2 @@
 a
-b
+B
--- a/two.txt
+++ b/two.txt
@@ -1,2 +1,2 @@
 hello
-WRONG_LINE
+WORLD
";
        let err = tool.execute(json!({"patch": bad_patch}), &ctx).await.unwrap_err();
        assert!(matches!(err, qioqio_core::CoreError::Conflict(_)));
        assert_eq!(fs::read_to_string(&f1).unwrap(), "a\nb\nc\nd\ne\nf\n");
        assert_eq!(fs::read_to_string(&f2).unwrap(), "hello\nworld\n");

        // Valid multi-file + multi-hunk + create + delete patch
        let good_patch = "\
--- a/one.txt
+++ b/one.txt
@@ -1,2 +1,2 @@
 a
-b
+B
@@ -5,2 +5,2 @@
 e
-f
+F
--- /dev/null
+++ b/created.txt
@@ -0,0 +1,2 @@
+line1
+line2
--- a/obsolete.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";
        let ok = tool.execute(json!({"patch": good_patch}), &ctx).await.unwrap();
        assert!(!ok.is_error);
        assert_eq!(fs::read_to_string(&f1).unwrap(), "a\nB\nc\nd\ne\nF\n");
        assert_eq!(
            fs::read_to_string(dir.path().join("created.txt")).unwrap(),
            "line1\nline2\n"
        );
        assert!(!f_del.exists());

        // Traversal in patch header blocked
        let evil_patch = "\
--- a/../../evil.txt
+++ b/../../evil.txt
@@ -0,0 +1 @@
+pwn
";
        assert!(tool.execute(json!({"patch": evil_patch, "strip_prefix": 1}), &ctx).await.is_err());
    }

    #[tokio::test]
    async fn read_and_hashline_edit_preserves_crlf_and_no_trailing_newline() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("crlf.txt");
        fs::write(&file, "alpha\r\nbeta\r\ngamma\r\ndelta\r\n").unwrap();

        let ctx = test_ctx(dir.path());
        let read_out = ReadTool::new()
            .execute(json!({"path": "crlf.txt"}), &ctx)
            .await
            .unwrap();
        assert!(!read_out.is_error);
        // ReadTool hashes clean line text without trailing '\r'
        let h_alpha = compute_line_hash("alpha");
        let h_beta = compute_line_hash("beta");
        let h_gamma = compute_line_hash("gamma");
        let h_delta = compute_line_hash("delta");
        assert!(read_out.content.contains(&format!("1:{h_alpha}| alpha")));
        assert!(read_out.content.contains(&format!("2:{h_beta}| beta")));
        assert!(!read_out.content.contains('\r'));

        // Replace + insert_after (with CRLF in new_content too) + delete on CRLF file
        let edit_out = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "crlf.txt",
                    "edits": [
                        {
                            "start_line": 2,
                            "start_hash": h_beta,
                            "operation": "replace",
                            "new_content": "BETA\r\nBETA2"
                        },
                        {
                            "start_line": 3,
                            "start_hash": h_gamma,
                            "operation": "delete"
                        },
                        {
                            "start_line": 4,
                            "start_hash": h_delta,
                            "operation": "insert_after",
                            "new_content": "omega\nzeta"
                        }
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

        // No-trailing-newline CRLF file: replace, insert_after, delete preserve CRLF & lack of trailing newline
        let no_nl_file = dir.path().join("crlf_no_nl.txt");
        fs::write(&no_nl_file, "one\r\ntwo\r\nthree").unwrap();

        let step1 = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "crlf_no_nl.txt",
                    "edits": [
                        {
                            "start_line": 2,
                            "start_hash": compute_line_hash("two"),
                            "operation": "replace",
                            "new_content": "TWO"
                        },
                        {
                            "start_line": 3,
                            "start_hash": compute_line_hash("three"),
                            "operation": "insert_after",
                            "new_content": "four"
                        }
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

        let step2 = HashlineEditTool::new()
            .execute(
                json!({
                    "path": "crlf_no_nl.txt",
                    "edits": [
                        {
                            "start_line": 4,
                            "start_hash": compute_line_hash("four"),
                            "operation": "delete"
                        }
                    ]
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
    async fn apply_patch_preserves_crlf_line_endings() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("win.txt");
        fs::write(&file, "alpha\r\nbeta\r\ngamma\r\ndelta\r\n").unwrap();

        let no_nl = dir.path().join("win_no_nl.txt");
        fs::write(&no_nl, "first\r\nsecond").unwrap();

        let ctx = test_ctx(dir.path());
        let patch = "\
--- a/win.txt
+++ b/win.txt
@@ -1,4 +1,5 @@
 alpha
-beta
+BETA
+BETA_EXTRA
 gamma
 delta
--- a/win_no_nl.txt
+++ b/win_no_nl.txt
@@ -1,2 +1,2 @@
 first
-second
\\ No newline at end of file
+SECOND
\\ No newline at end of file
";
        let out = ApplyPatchTool::new()
            .execute(json!({"patch": patch}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "alpha\r\nBETA\r\nBETA_EXTRA\r\ngamma\r\ndelta\r\n"
        );
        assert_eq!(
            fs::read_to_string(&no_nl).unwrap(),
            "first\r\nSECOND"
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

        // Before grant, outside directory is blocked.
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
