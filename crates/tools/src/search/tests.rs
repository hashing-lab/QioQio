    use super::*;
    use std::path::{Path, PathBuf};

    use qioqio_core::{Tool, ToolContext};
    use serde_json::{Value, json};
    use qioqio_core::{AgentId, SessionId};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    fn test_ctx(root: &Path) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
    }

    fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::io::Write;
        let path = dir.join(name);
        let (mut file, temp_path) = tempfile::NamedTempFile::new_in(dir).unwrap().into_parts();
        file.write_all(body.as_bytes()).unwrap();
        file.sync_all().unwrap();
        let mut perms = file.metadata().unwrap().permissions();
        perms.set_mode(0o755);
        file.set_permissions(perms).unwrap();
        drop(file);
        temp_path.persist(&path).unwrap();
        path
    }

    #[tokio::test]
    async fn audited_rg_real_binary_exit_codes_and_flag_guard() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.rs"), "fn target_fn() {}\nlet flag = \"-e\";\n").unwrap();
        fs::write(dir.path().join("b.rs"), "fn other() {}\n").unwrap();
        let ctx = test_ctx(dir.path());
        let rg = AuditedRgTool::new();

        // Exit 0 default files_with_matches
        let m0 = rg
            .execute(json!({"pattern": "target_fn"}), &ctx)
            .await
            .unwrap();
        assert!(!m0.is_error);
        assert_eq!(m0.metadata["exit_code"], json!(0));
        assert!(m0.content.contains("a.rs"));
        assert!(!m0.content.contains("b.rs"));

        // Content mode
        let mc = rg
            .execute(json!({"pattern": "target_fn", "mode": "content"}), &ctx)
            .await
            .unwrap();
        assert!(!mc.is_error);
        assert!(mc.content.contains("1:"));

        // Flag-like pattern guarded by `--`
        let flag_m = rg
            .execute(json!({"pattern": "-e", "fixed_strings": true}), &ctx)
            .await
            .unwrap();
        assert!(!flag_m.is_error);
        assert_eq!(flag_m.metadata["exit_code"], json!(0));
        assert!(flag_m.content.contains("a.rs"));

        // Exit 1 -> zero matches, NOT an error!
        let m1 = rg
            .execute(json!({"pattern": "definitely_not_found_xyz_123"}), &ctx)
            .await
            .unwrap();
        assert!(!m1.is_error);
        assert_eq!(m1.metadata["exit_code"], json!(1));
        assert_eq!(m1.metadata["match_count"], json!(0));

        // Exit 2 -> invalid regex -> is_error = true
        let m2 = rg
            .execute(json!({"pattern": "(unclosed"}), &ctx)
            .await
            .unwrap();
        assert!(m2.is_error);
        assert_eq!(m2.metadata["exit_code"], json!(2));

        // Path traversal blocked
        assert!(
            rg.execute(json!({"pattern": "x", "path": "../"}), &ctx)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn audited_rg_mock_script_verifies_args_and_missing_binary() {
        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("f.txt"), "hello").unwrap();

        let args_log = dir.path().join("rg_args.log");
        let mock_rg = write_exec_script(
            dir.path(),
            "mock_rg",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\necho 'f.txt'\nexit 0\n",
                args_log.display()
            ),
        );

        let ctx = test_ctx(&ws);
        let tool = AuditedRgTool::with_binary(&mock_rg);
        let res = tool
            .execute(json!({"pattern": "hello", "glob": "*.txt"}), &ctx)
            .await
            .unwrap();
        assert!(!res.is_error);
        let logged = fs::read_to_string(&args_log).unwrap();
        assert!(logged.contains("--files-with-matches"));
        assert!(logged.contains("--glob"));
        assert!(logged.contains("--\nhello\n"));

        let missing = AuditedRgTool::with_binary(dir.path().join("no_such_rg"))
            .execute(json!({"pattern": "hello"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(missing, qioqio_core::CoreError::Tool { .. }));
    }

    #[tokio::test]
    async fn ast_grep_wrapper_missing_probe_and_mock_execution() {
        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
        let ctx = test_ctx(&ws);

        // Missing binary returns structured CoreError::Tool (from ToolError::BinaryNotFound)
        let missing_tool = AstGrepWrapperTool::with_probe_candidates(vec![
            "nonexistent-ast-grep-bin-1".to_owned(),
            "nonexistent-ast-grep-bin-2".to_owned(),
        ]);
        let err = missing_tool
            .execute(json!({"pattern": "fn $NAME()"}), &ctx)
            .await
            .unwrap_err();
        assert!(
            matches!(err, qioqio_core::CoreError::Tool { ref tool_name, .. } if tool_name == "ast_grep_wrapper")
        );

        // Rejects a fake `sg` (like shadow-utils sg) whose `--version` lacks `ast-grep`
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let sg_shadow = write_exec_script(
            &bin_dir,
            "sg",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'shadow-utils 1.0'; exit 0; fi\nexit 99\n",
        );
        let shadow_probe = AstGrepWrapperTool::with_probe_candidates(vec![
            sg_shadow.display().to_string(),
        ]);
        let err_shadow = shadow_probe
            .execute(json!({"pattern": "fn $X()"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err_shadow, qioqio_core::CoreError::Tool { .. }));

        // Valid mock script: exit 0, exit 1, exit 2
        let args_log = dir.path().join("sg_args.log");
        let mock_sg = write_exec_script(
            &bin_dir,
            "ast-grep-mock",
            &format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "ast-grep 0.30.0"
  exit 0
fi
printf '%s\n' "$@" > "{}"
case "$*" in
  *NO_MATCH*)
    exit 1
    ;;
  *BAD_SYNTAX*)
    echo "invalid pattern" >&2
    exit 2
    ;;
  *)
    echo '[{{"file":"main.rs","text":"fn main() {{}}"}}]'
    exit 0
    ;;
esac
"#,
                args_log.display()
            ),
        );

        // Probe fallback: missing first candidate, falls back to mock_sg
        let fallback_tool = AstGrepWrapperTool::with_probe_candidates(vec![
            "definitely-missing-ast-grep-xyz".to_owned(),
            mock_sg.display().to_string(),
        ]);
        let ok = fallback_tool
            .execute(json!({"pattern": "fn $NAME()", "lang": "rust"}), &ctx)
            .await
            .unwrap();
        assert!(!ok.is_error);
        assert_eq!(ok.metadata["exit_code"], json!(0));
        assert!(ok.content.contains("main.rs"));
        let logged = fs::read_to_string(&args_log).unwrap();
        assert!(logged.contains("run\n--pattern\nfn $NAME()\n--lang\nrust\n--json\n"));

        // Exit 1 -> empty, is_error = false
        let explicit = AstGrepWrapperTool::with_binary(&mock_sg);
        let empty = explicit
            .execute(json!({"pattern": "NO_MATCH"}), &ctx)
            .await
            .unwrap();
        assert!(!empty.is_error);
        assert_eq!(empty.metadata["exit_code"], json!(1));

        // Exit 2 -> is_error = true + stderr
        let bad = explicit
            .execute(json!({"pattern": "BAD_SYNTAX"}), &ctx)
            .await
            .unwrap();
        assert!(bad.is_error);
        assert_eq!(bad.metadata["exit_code"], json!(2));
        assert!(bad.content.contains("invalid pattern"));
    }

    #[tokio::test]
    async fn audited_rg_enforces_denied_paths_and_symlinks_across_all_modes() {
        use qioqio_core::{SandboxHandle, SandboxKind};
        use std::collections::BTreeMap;
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join("secrets")).unwrap();
        fs::create_dir_all(ws.join("other/secrets")).unwrap();
        fs::write(ws.join("public.txt"), "SHARED_TOKEN public_val\n").unwrap();
        fs::write(ws.join("other/secrets/ok.txt"), "SHARED_TOKEN allowed_nested\n").unwrap();
        fs::write(ws.join("secrets/key.txt"), "SHARED_TOKEN PRIVATE_CRED=hunter2\n").unwrap();
        symlink(ws.join("secrets"), ws.join("link_to_secrets")).unwrap();
        symlink(ws.join("secrets/key.txt"), ws.join("link_to_key.txt")).unwrap();

        let mut ctx = test_ctx(&ws);
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "sb-rg".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: ws.clone(),
            work_dir: ws.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![],
            denied_paths: vec![ws.join("secrets")],
            network_allowed: false,
            metadata: BTreeMap::new(),
        });

        let rg = AuditedRgTool::new();
        for mode in ["files_with_matches", "content", "count"] {
            // Mixed matches: public.txt + other/secrets/ok.txt kept; secrets/key.txt + symlinks excluded
            let out = rg
                .execute(
                    json!({"pattern": "SHARED_TOKEN", "path": ".", "mode": mode, "glob": "*"}),
                    &ctx,
                )
                .await
                .unwrap();
            assert!(!out.is_error, "mode={mode}");
            assert_eq!(out.metadata["exit_code"], json!(0));
            assert!(out.content.contains("public.txt"), "mode={mode}: {}", out.content);
            assert!(
                out.content.contains("other/secrets/ok.txt"),
                "nested non-denied dir with same name should remain visible: {}",
                out.content
            );
            assert!(!out.content.contains("PRIVATE_CRED"), "mode={mode} leaked secret");
            assert!(!out.content.contains("key.txt"), "mode={mode} leaked denied filename");

            // All matches inside denied_paths -> clean empty zero-match output (exit_code = 1, is_error = false)
            let only_denied = rg
                .execute(
                    json!({"pattern": "PRIVATE_CRED", "path": ".", "mode": mode}),
                    &ctx,
                )
                .await
                .unwrap();
            assert!(!only_denied.is_error, "mode={mode}");
            assert_eq!(only_denied.metadata["exit_code"], json!(1));
            assert_eq!(only_denied.metadata["match_count"], json!(0));
            assert!(!only_denied.content.contains("PRIVATE_CRED"));
            assert!(!only_denied.content.contains("key.txt"));
        }

        // Post-filter defense-in-depth: even if a binary ignores --glob and emits denied & symlink paths
        let mock_leaky_rg = write_exec_script(
            dir.path(),
            "leaky_rg",
            r#"#!/bin/sh
mode="files"
for a in "$@"; do
  case "$a" in
    --line-number) mode="content" ;;
    --count) mode="count" ;;
  esac
done
case "$mode" in
  files)
    echo "secrets/key.txt"
    echo "link_to_secrets/key.txt"
    echo "link_to_key.txt"
    echo "public.txt"
    ;;
  content)
    echo "secrets/key.txt:1:1:PRIVATE_CRED=hunter2"
    echo "link_to_secrets/key.txt:1:1:PRIVATE_CRED=hunter2"
    echo "link_to_key.txt:1:1:PRIVATE_CRED=hunter2"
    echo "public.txt:1:1:SHARED_TOKEN public_val"
    ;;
  count)
    echo "secrets/key.txt:1"
    echo "link_to_secrets/key.txt:1"
    echo "link_to_key.txt:1"
    echo "public.txt:1"
    ;;
esac
exit 0
"#,
        );
        let mock_tool = AuditedRgTool::with_binary(&mock_leaky_rg);
        for mode in ["files_with_matches", "content", "count"] {
            let res = mock_tool
                .execute(json!({"pattern": "anything", "path": ".", "mode": mode}), &ctx)
                .await
                .unwrap();
            assert!(!res.is_error);
            assert_eq!(res.metadata["match_count"], json!(1));
            assert!(res.content.contains("public.txt"));
            assert!(!res.content.contains("secrets/"));
            assert!(!res.content.contains("link_to_secrets"));
            assert!(!res.content.contains("link_to_key"));
            assert!(!res.content.contains("PRIVATE_CRED"));
        }
    }

    #[tokio::test]
    async fn ast_grep_wrapper_enforces_denied_paths_json_and_text_modes() {
        use qioqio_core::{SandboxHandle, SandboxKind};
        use std::collections::BTreeMap;
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::create_dir_all(ws.join("secrets")).unwrap();
        fs::write(ws.join("src/ok.rs"), "fn ok() {}\n").unwrap();
        fs::write(ws.join("secrets/secret.rs"), "fn secret() {}\n").unwrap();
        symlink(ws.join("secrets"), ws.join("link_to_secrets")).unwrap();

        let mut ctx = test_ctx(&ws);
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "sb-sg".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: ws.clone(),
            work_dir: ws.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![],
            denied_paths: vec![ws.join("secrets")],
            network_allowed: false,
            metadata: BTreeMap::new(),
        });

        let mock_sg = write_exec_script(
            dir.path(),
            "mock_ast_grep_denied",
            r#"#!/bin/sh
case "$*" in
  *ONLY_DENIED_JSON*)
    echo '[{"file":"secrets/secret.rs","text":"fn secret() {}"},{"path":"link_to_secrets/secret.rs","text":"fn secret() {}"}]'
    exit 0
    ;;
  *JSONL_STREAM*)
    echo '{"file":"secrets/secret.rs","text":"fn secret() {}"}'
    echo '{"path":"link_to_secrets/secret.rs","text":"fn secret() {}"}'
    echo '{"file":"src/ok.rs","text":"fn ok() {}"}'
    exit 0
    ;;
  *--json*)
    echo '[{"file":"secrets/secret.rs","text":"fn secret() {}"},{"file":"link_to_secrets/secret.rs","text":"fn secret() {}"},{"file":"src/ok.rs","text":"fn ok() {}"}]'
    exit 0
    ;;
  *ONLY_DENIED_TEXT*)
    echo "secrets/secret.rs:1:1:fn secret() {}"
    echo "link_to_secrets/secret.rs"
    echo "1 │ fn secret() {}"
    echo "  │ ^^^^^^^^^^^^^^"
    exit 0
    ;;
  *)
    echo "secrets/secret.rs:1:1:fn secret() {}"
    echo "link_to_secrets/secret.rs"
    echo "1 │ fn secret() {}"
    echo "  │ ^^^^^^^^^^^^^^"
    echo ""
    echo "src/ok.rs:1:1:fn ok() {}"
    exit 0
    ;;
esac
"#,
        );
        let tool = AstGrepWrapperTool::with_binary(&mock_sg);

        // 1) JSON array mode: drops denied + symlinked, keeps allowed, updates match_count
        let json_mixed = tool
            .execute(json!({"pattern": "fn $X()", "path": ".", "json": true}), &ctx)
            .await
            .unwrap();
        assert!(!json_mixed.is_error);
        assert_eq!(json_mixed.metadata["match_count"], json!(1));
        let arr: Value = serde_json::from_str(&json_mixed.content).unwrap();
        assert_eq!(arr.as_array().unwrap().len(), 1);
        assert_eq!(arr[0]["file"], json!("src/ok.rs"));

        // 2) JSON array mode when all matches are denied -> returns "[]" with is_error = false
        let json_all_denied = tool
            .execute(
                json!({"pattern": "ONLY_DENIED_JSON", "path": ".", "json": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!json_all_denied.is_error);
        assert_eq!(json_all_denied.content, "[]");
        assert_eq!(json_all_denied.metadata["match_count"], json!(0));

        // 3) JSON-lines stream mode
        let jsonl = tool
            .execute(
                json!({"pattern": "JSONL_STREAM", "path": ".", "json": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!jsonl.is_error);
        assert_eq!(jsonl.metadata["match_count"], json!(1));
        let jsonl_arr: Value = serde_json::from_str(&jsonl.content).unwrap();
        assert_eq!(jsonl_arr.as_array().unwrap().len(), 1);
        assert_eq!(jsonl_arr[0]["file"], json!("src/ok.rs"));

        // 4) Text mode (json: false): drops denied lines and heading blocks, keeps src/ok.rs
        let text_mixed = tool
            .execute(json!({"pattern": "fn $X()", "path": ".", "json": false}), &ctx)
            .await
            .unwrap();
        assert!(!text_mixed.is_error);
        assert!(text_mixed.content.contains("src/ok.rs"));
        assert!(!text_mixed.content.contains("secrets/"));
        assert!(!text_mixed.content.contains("link_to_secrets"));
        assert!(!text_mixed.content.contains("fn secret"));

        // 5) Text mode when all matches are denied -> clean empty output, is_error = false
        let text_all_denied = tool
            .execute(
                json!({"pattern": "ONLY_DENIED_TEXT", "path": ".", "json": false}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!text_all_denied.is_error);
        assert_eq!(text_all_denied.content, "");
        assert_eq!(text_all_denied.metadata["match_count"], json!(0));
    }

    #[tokio::test]
    async fn ast_grep_wrapper_enforces_denied_paths_whitespace_and_fail_closed_json() {
        use qioqio_core::{SandboxHandle, SandboxKind};
        use std::collections::BTreeMap;

        let dir = tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join("secrets")).unwrap();
        fs::create_dir_all(ws.join("allowed dir")).unwrap();
        fs::write(
            ws.join("secrets/my secret.rs"),
            "fn space_leak() {}\n",
        )
        .unwrap();
        fs::write(
            ws.join("allowed dir/my file.rs"),
            "fn ok() {}\nlet note = \"secrets/my secret.rs:1:1:literal\";\n",
        )
        .unwrap();

        let mut ctx = test_ctx(&ws);
        ctx.sandbox_handle = Some(SandboxHandle {
            id: "sb-sg-ws".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: ws.clone(),
            work_dir: ws.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![],
            denied_paths: vec![ws.join("secrets")],
            network_allowed: false,
            metadata: BTreeMap::new(),
        });

        let mock_sg = write_exec_script(
            dir.path(),
            "mock_ast_grep_spaces",
            r#"#!/bin/sh
case "$*" in
  *HEADING_SPACES*)
    echo "secrets/my secret.rs"
    echo "1 │ fn space_leak() {}"
    echo "  │ ^^^^^^^^^^^^^^^^^^"
    echo "^^^^^^^^^^^^^^^^^^^^^^"
    echo ""
    echo "allowed dir/my file.rs"
    echo "1 │ fn ok() {}"
    echo "2 │ let note = \"secrets/my secret.rs:1:1:literal\";"
    echo "  │ ^^^^^^^^^^"
    exit 0
    ;;
  *COLON_SPACES*)
    echo "secrets/my secret.rs:1:1:fn space_leak() {}"
    echo "secrets/my secret.rs:1:fn space_leak_no_col() {}"
    echo "allowed dir/my file.rs:1:1:fn ok() {}"
    exit 0
    ;;
  *JSON_MISSING_PATH*)
    echo '[{"text":"no_path_leak"},{"file":"secrets/my secret.rs","text":"fn space_leak() {}"},{"file":"allowed dir/my file.rs","text":"fn ok() {}"}]'
    exit 0
    ;;
  *JSONL_MISSING_PATH*)
    echo '{"text":"no_path_stream_leak"}'
    echo '{"path":"secrets/my secret.rs","text":"fn space_leak() {}"}'
    echo '{"file":"allowed dir/my file.rs","text":"fn ok() {}"}'
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
        );
        let tool = AstGrepWrapperTool::with_binary(&mock_sg);

        // 1) Heading-block mode (json: false) with spaces in denied and allowed paths
        let heading_res = tool
            .execute(
                json!({"pattern": "HEADING_SPACES", "path": ".", "json": false}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!heading_res.is_error);
        assert!(heading_res.content.contains("allowed dir/my file.rs"));
        assert!(heading_res.content.contains("1 │ fn ok() {}"));
        assert!(
            heading_res
                .content
                .contains("2 │ let note = \"secrets/my secret.rs:1:1:literal\";")
        );
        assert!(!heading_res.content.contains("fn space_leak"));
        assert!(!heading_res.content.contains("^^^^^^^^^^^^^^^^^^"));
        assert!(
            !heading_res
                .content
                .lines()
                .any(|l| l.trim() == "secrets/my secret.rs")
        );

        // 2) Colon-line mode (json: false) with spaces in denied and allowed paths
        let colon_res = tool
            .execute(
                json!({"pattern": "COLON_SPACES", "path": ".", "json": false}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!colon_res.is_error);
        assert_eq!(
            colon_res.content,
            "allowed dir/my file.rs:1:1:fn ok() {}"
        );

        // 3) JSON array fail-closed when objects lack file/path metadata
        let json_res = tool
            .execute(
                json!({"pattern": "JSON_MISSING_PATH", "path": ".", "json": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!json_res.is_error);
        assert_eq!(json_res.metadata["match_count"], json!(1));
        let arr: Value = serde_json::from_str(&json_res.content).unwrap();
        assert_eq!(arr.as_array().unwrap().len(), 1);
        assert_eq!(arr[0]["file"], json!("allowed dir/my file.rs"));

        // 4) JSON-lines fail-closed when objects lack file/path metadata
        let jsonl_res = tool
            .execute(
                json!({"pattern": "JSONL_MISSING_PATH", "path": ".", "json": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!jsonl_res.is_error);
        assert_eq!(jsonl_res.metadata["match_count"], json!(1));
        let jsonl_arr: Value = serde_json::from_str(&jsonl_res.content).unwrap();
        assert_eq!(jsonl_arr.as_array().unwrap().len(), 1);
        assert_eq!(jsonl_arr[0]["file"], json!("allowed dir/my file.rs"));
    }
