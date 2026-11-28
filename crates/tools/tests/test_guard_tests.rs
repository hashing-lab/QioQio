use std::collections::HashMap;
use std::path::PathBuf;

use qioqio_tools::{
    TestTamperKind, compute_line_hash, detect_apply_patch_test_tampering,
    detect_test_assertion_tampering, detect_tool_test_tampering, is_assertion_line,
    is_test_file_path, preview_hashline_edit,
};
use serde_json::json;

#[test]
fn test_file_path_and_assertion_line_classification() {
    for p in [
        "tests/mux_session_tests.rs",
        "crates/tools/tests/subagent.rs",
        "src/parser_test.rs",
        "pkg/handler_test.go",
        "test/Vault.t.sol",
        "python/test_login.py",
        "web/src/app.test.ts",
        "web/src/app.spec.tsx",
        "web/__tests__/Button.js",
    ] {
        assert!(is_test_file_path(p), "expected '{p}' to be test file");
    }

    for p in [
        "src/lib.rs",
        "src/attest.rs",
        "src/test_helpers.rs",
        "docs/testing.md",
    ] {
        assert!(!is_test_file_path(p), "expected '{p}' NOT to be test file");
    }

    for line in [
        "    assert_eq!(got, 42);",
        "assert!(ok);",
        "#[should_panic(expected = \"boom\")]",
        "        assertEq(vault.balance(), 0);",
        "        vm.expectRevert(Unauthorized.selector);",
        "    assert resp.status_code == 200",
        "    self.assertEqual(a, b)",
        "    expect(res).toBe(true);",
        "    if err != nil { t.Fatalf(\"failed: %v\", err) }",
    ] {
        assert!(is_assertion_line(line), "expected assertion line: {line}");
    }

    for line in [
        "// assert_eq!(a, b);",
        "# assert x == 1",
        "/* expect(1).toBe(1); */",
        "let x = acquire(lock);",
        "fn helper() -> usize { 1 }",
    ] {
        assert!(!is_assertion_line(line), "unexpected assertion line: {line}");
    }
}

#[test]
fn detect_test_assertion_tampering_allows_additions_and_shifts_but_flags_removals() {
    let old = "\
#[test]
fn vault_invariant() {
    let x = 1 + 1;
    assert_eq!(x, 2);
    assert!(x > 0);
}
";

    // Adding new comments/lines/assertions without removing old ones is allowed.
    let shifted_and_added = "\
#[test]
fn vault_invariant() {
    // added setup comment
    let x = 1 + 1;
    assert_eq!(x, 2);
    assert!(x > 0);
    assert_ne!(x, 99);
}
";
    assert!(detect_test_assertion_tampering("tests/vault.rs", old, shifted_and_added).is_none());

    // Non-test file edits are never flagged.
    assert!(detect_test_assertion_tampering("src/vault.rs", old, "fn x() {}\n").is_none());

    // Deleting an assertion is flagged.
    let deleted = "\
#[test]
fn vault_invariant() {
    let x = 1 + 1;
    assert_eq!(x, 2);
}
";
    let f_del = detect_test_assertion_tampering("tests/vault.rs", old, deleted).unwrap();
    assert_eq!(f_del.kind, TestTamperKind::AssertionDeleted);
    assert_eq!(f_del.removed_assertions, vec!["assert!(x > 0);"]);

    // Commenting out an assertion is flagged.
    let commented = "\
#[test]
fn vault_invariant() {
    let x = 1 + 1;
    // assert_eq!(x, 2);
    assert!(x > 0);
}
";
    let f_cmt = detect_test_assertion_tampering("tests/vault.rs", old, commented).unwrap();
    assert_eq!(f_cmt.kind, TestTamperKind::AssertionDeleted);
    assert_eq!(f_cmt.removed_assertions, vec!["assert_eq!(x, 2);"]);

    // Modifying/weakening an assertion is flagged as AssertionModified.
    let weakened = "\
#[test]
fn vault_invariant() {
    let x = 1 + 1;
    assert_eq!(x, 2);
    assert!(x >= 0);
}
";
    let f_mod = detect_test_assertion_tampering("tests/vault.rs", old, weakened).unwrap();
    assert_eq!(f_mod.kind, TestTamperKind::AssertionModified);
    assert_eq!(f_mod.removed_assertions, vec!["assert!(x > 0);"]);

    // Clearing the test file is flagged as TestFileCleared.
    let f_clr = detect_test_assertion_tampering("tests/vault.rs", old, "   \n").unwrap();
    assert_eq!(f_clr.kind, TestTamperKind::TestFileCleared);
}

#[test]
fn detect_tool_test_tampering_across_write_hashline_edit_and_apply_patch() {
    let sol_test = "\
contract VaultTest {
    function testWithdraw() public {
        assertEq(vault.totalAssets(), 100);
        assertTrue(vault.paused() == false);
    }
}
";
    let existing = HashMap::from([("test/Vault.t.sol", sol_test.to_owned())]);
    let mut reader = |p: &str| existing.get(p).cloned();

    // 1. write tool deleting an assertion
    let write_args = json!({
        "path": "test/Vault.t.sol",
        "content": "contract VaultTest {\n    function testWithdraw() public {\n        assertEq(vault.totalAssets(), 100);\n    }\n}\n"
    });
    let write_findings = detect_tool_test_tampering("write", &write_args, &mut reader).unwrap();
    assert_eq!(write_findings.len(), 1);
    assert_eq!(write_findings[0].kind, TestTamperKind::AssertionDeleted);

    // 2. hashline_edit tool weakening line 3
    let line3 = "        assertEq(vault.totalAssets(), 100);";
    let hashline_args = json!({
        "path": "test/Vault.t.sol",
        "edits": [{
            "start_line": 3,
            "start_hash": compute_line_hash(line3),
            "operation": "replace",
            "new_content": "        assertEq(vault.totalAssets(), 0);"
        }]
    });
    let previewed = preview_hashline_edit(sol_test, &hashline_args).unwrap();
    assert!(previewed.contains("assertEq(vault.totalAssets(), 0);"));
    let hl_findings =
        detect_tool_test_tampering("hashline_edit", &hashline_args, &mut reader).unwrap();
    assert_eq!(hl_findings.len(), 1);
    assert_eq!(hl_findings[0].kind, TestTamperKind::AssertionModified);

    // 3. apply_patch deleting a test file and adding a new test assertion cleanly
    let patch = "\
--- a/tests/auth_test.py
+++ /dev/null
@@ -1,2 +0,0 @@
-def test_admin():
-    assert is_admin()
--- a/tests/ok_test.rs
+++ b/tests/ok_test.rs
@@ -1,3 +1,4 @@
 fn test_ok() {
     assert_eq!(1, 1);
+    assert_ne!(1, 2);
 }
";
    let patch_findings = detect_apply_patch_test_tampering(patch, 1).unwrap();
    assert_eq!(patch_findings.len(), 1);
    assert_eq!(patch_findings[0].path, PathBuf::from("tests/auth_test.py"));
    assert_eq!(patch_findings[0].kind, TestTamperKind::TestFileDeleted);
    assert_eq!(patch_findings[0].removed_assertions, vec!["assert is_admin()"]);
}

#[test]
fn apply_patch_pure_deletion_hunk_reports_assertion_deleted_not_file_cleared() {
    let unified_patch = "\
--- a/tests/vault_test.rs
+++ b/tests/vault_test.rs
@@ -1,4 +1,3 @@
 fn test_vault() {
     assert_eq!(1, 1);
-    assert_eq!(2, 2);
 }
";
    let findings = detect_apply_patch_test_tampering(unified_patch, 1).unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].path, PathBuf::from("tests/vault_test.rs"));
    assert_eq!(findings[0].kind, TestTamperKind::AssertionDeleted);
    assert_eq!(findings[0].removed_assertions, vec!["assert_eq!(2, 2);"]);
    assert!(findings[0].summary.starts_with("AssertionDeleted"));

    let update_patch = "\
*** Begin Patch
*** Update File: tests/vault_test.rs
@@
-    assert!(ok);
*** End Patch
";
    let update_findings = detect_apply_patch_test_tampering(update_patch, 1).unwrap();
    assert_eq!(update_findings.len(), 1);
    assert_eq!(update_findings[0].kind, TestTamperKind::AssertionDeleted);
    assert_eq!(update_findings[0].removed_assertions, vec!["assert!(ok);"]);

    // Full-file write clearing an entire test file still reports TestFileCleared.
    let old = "fn test_x() {\n    assert_eq!(1, 1);\n}\n".to_owned();
    let clear_args = json!({
        "path": "tests/vault_test.rs",
        "content": ""
    });
    let clear_findings =
        detect_tool_test_tampering("write", &clear_args, |_| Some(old.clone())).unwrap();
    assert_eq!(clear_findings.len(), 1);
    assert_eq!(clear_findings[0].kind, TestTamperKind::TestFileCleared);
}
