use super::*;
use std::path::Path;

use qioqio_core::{
    AgentId, CoreError, Durability, HarnessPlugin, SessionId, Tool, ToolContext,
};
use serde_json::json;
use tempfile::TempDir;

fn test_ctx(dir: &Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::from_string("a1"), dir.to_path_buf())
}

#[tokio::test]
async fn m01_rg_exit_codes_modes_and_path_traversal() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("alpha.rs"), "fn target_fn() {}\nlet x = 1;\n").unwrap();
    std::fs::write(dir.path().join("beta.rs"), "fn target_fn() {}\n").unwrap();

    let plugin = ExactSearchPlugin::default();
    assert_eq!(plugin.metadata().durability, Durability::Substrate);
    let tools = plugin.tools();
    let rg = tools.iter().find(|t| t.spec().name == "audited_rg").unwrap();
    assert!(rg.is_concurrency_safe());

    let ctx = test_ctx(dir.path());

    // Exit 0 default files_with_matches
    let out = rg
        .execute(json!({"pattern": "target_fn"}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(out.metadata.get("exit_code"), Some(&json!(0)));
    assert_eq!(out.metadata.get("mode"), Some(&json!("files_with_matches")));
    assert!(out.content.contains("alpha.rs"));
    assert!(out.content.contains("beta.rs"));
    assert!(!out.content.contains("fn target_fn"));

    // Matches mode
    let out_m = rg
        .execute(json!({"pattern": "target_fn", "mode": "matches"}), &ctx)
        .await
        .unwrap();
    assert!(!out_m.is_error);
    assert!(out_m.content.contains("fn target_fn"));

    // Exit 1 -> non-error empty result
    let out_empty = rg
        .execute(json!({"pattern": "definitely_absent_xyz_999"}), &ctx)
        .await
        .unwrap();
    assert!(!out_empty.is_error);
    assert_eq!(out_empty.metadata.get("exit_code"), Some(&json!(1)));
    assert_eq!(out_empty.metadata.get("match_count"), Some(&json!(0)));

    // Exit 2 -> real error (invalid regex)
    let out_err = rg
        .execute(json!({"pattern": "[unclosed_regex"}), &ctx)
        .await
        .unwrap();
    assert!(out_err.is_error);
    assert_eq!(out_err.metadata.get("exit_code"), Some(&json!(2)));

    // Path traversal rejected fail-closed
    let err = rg
        .execute(
            json!({"pattern": "root", "path": "../../etc/passwd"}),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::SafetyViolation(_)));
}

#[cfg(unix)]
#[tokio::test]
async fn m01_ast_grep_absent_and_mock_binary() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let ctx = test_ctx(dir.path());

    // 1. Non-existent ast-grep degrades cleanly without panicking
    let missing_cfg = ExactSearchConfig {
        ast_grep_binary: Some(dir.path().join("no-such-ast-grep")),
        ..Default::default()
    };
    let missing_tool = AstGrepTool::new(missing_cfg);
    let out_missing = missing_tool
        .execute(json!({"pattern": "fn $NAME()"}), &ctx)
        .await
        .unwrap();
    assert!(out_missing.is_error);
    assert_eq!(out_missing.metadata.get("available"), Some(&json!(false)));

    // 2. Linux /usr/bin/sg lookalike whose --version lacks "ast-grep" must be rejected
    let fake_sg = dir.path().join("fake-sg");
    std::fs::write(&fake_sg, "#!/bin/sh\necho 'shadow setgroups 1.0'\n").unwrap();
    let mut perms = std::fs::metadata(&fake_sg).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_sg, perms).unwrap();
    let fake_tool = AstGrepTool::new(ExactSearchConfig {
        ast_grep_binary: Some(fake_sg),
        ..Default::default()
    });
    let out_fake = fake_tool
        .execute(json!({"pattern": "fn $NAME()"}), &ctx)
        .await
        .unwrap();
    assert!(out_fake.is_error);
    assert_eq!(out_fake.metadata.get("available"), Some(&json!(false)));

    // 3. Valid mock ast-grep script covering exit 0, 1, 2
    let mock_sg = dir.path().join("mock-ast-grep");
    std::fs::write(
        &mock_sg,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "ast-grep 0.30.0"
  exit 0
fi
case "$*" in
  *MATCH_EMPTY*)
exit 1
;;
  *MATCH_ERR*)
echo "invalid syntax" >&2
exit 2
;;
  *)
echo '[{"file":"a.rs","text":"fn demo()"},{"file":"b.rs","text":"fn demo2()"}]'
exit 0
;;
esac
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&mock_sg).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_sg, perms).unwrap();

    let mock_tool = AstGrepTool::new(ExactSearchConfig {
        ast_grep_binary: Some(mock_sg),
        ..Default::default()
    });

    let ok = mock_tool
        .execute(json!({"pattern": "fn demo()", "max_results": 1}), &ctx)
        .await
        .unwrap();
    assert!(!ok.is_error);
    assert_eq!(ok.metadata.get("match_count"), Some(&json!(1)));
    assert_eq!(ok.metadata.get("truncated"), Some(&json!(true)));
    assert!(ok.content.contains("a.rs"));

    let empty = mock_tool
        .execute(json!({"pattern": "MATCH_EMPTY"}), &ctx)
        .await
        .unwrap();
    assert!(!empty.is_error);
    assert_eq!(empty.metadata.get("exit_code"), Some(&json!(1)));

    let err = mock_tool
        .execute(json!({"pattern": "MATCH_ERR"}), &ctx)
        .await
        .unwrap();
    assert!(err.is_error);
    assert_eq!(err.metadata.get("exit_code"), Some(&json!(2)));

    // 4. Reject leading '-' target paths to prevent ast-grep flag injection
    for flag_path in ["--update-all", "-U", "  --update-all"] {
        let inj = mock_tool
            .execute(json!({"pattern": "fn demo()", "path": flag_path}), &ctx)
            .await
            .unwrap_err();
        assert!(
            matches!(inj, CoreError::SafetyViolation(_)),
            "expected SafetyViolation for '{flag_path}', got {inj:?}"
        );
    }
}
