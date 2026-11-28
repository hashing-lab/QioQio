use std::fs;
use std::path::{Path, PathBuf};

use qioqio_tools::{
    RuleDoc, load_workspace_rules, match_rules_for_path, normalize_workspace_rel_path,
    parse_rule_doc,
};
use tempfile::tempdir;

#[test]
fn parse_cursor_mdc_comma_and_list_globs_and_always_apply() {
    let comma_raw = r#"---
description: Rust safety rules
globs: *.rs, crates/tools/**/*.rs
alwaysApply: false
---
Use Result everywhere.
"#;
    let doc = parse_rule_doc(".cursor/rules/rust.mdc", comma_raw).unwrap();
    assert_eq!(doc.source_path, PathBuf::from(".cursor/rules/rust.mdc"));
    assert_eq!(doc.description.as_deref(), Some("Rust safety rules"));
    assert_eq!(doc.globs, vec!["*.rs", "crates/tools/**/*.rs"]);
    assert!(!doc.always_apply);
    assert_eq!(doc.body.trim(), "Use Result everywhere.");
    assert!(doc.matches_path("src/lib.rs"));
    assert!(doc.matches_path("crates/tools/src/mux_session/mod.rs"));
    assert!(!doc.matches_path("README.md"));

    let list_raw = r#"---
globs:
  - *.sol
  - /src/**/*.ts
  - ./tests/**/*.ts
always_apply: true
---
Always keep strict types.
"#;
    let doc2 = parse_rule_doc(".cursor/rules/ts.mdc", list_raw).unwrap();
    assert_eq!(doc2.globs, vec!["*.sol", "src/**/*.ts", "tests/**/*.ts"]);
    assert!(doc2.always_apply);
    assert!(doc2.matches_path("docs/notes.md"));
    assert!(!doc2.matches_glob_only("docs/notes.md"));
    assert!(doc2.matches_glob_only("src/api/client.ts"));
}

#[test]
fn parse_claude_rules_with_paths_and_frontmatterless_markdown() {
    let claude_paths = r#"---
paths:
  - contracts/**/*.sol
  - test/**/*.t.sol
---
Check reentrancy before external calls.
"#;
    let doc = parse_rule_doc(".claude/rules/solidity.md", claude_paths).unwrap();
    assert_eq!(
        doc.globs,
        vec!["contracts/**/*.sol", "test/**/*.t.sol"]
    );
    assert!(doc.matches_path("contracts/vault/Vault.sol"));
    assert!(doc.matches_path("test/Vault.t.sol"));
    assert!(!doc.matches_path("src/main.rs"));

    let plain_md = "# General Rule\nDo not leak secrets.\n";
    let plain_doc = parse_rule_doc(".claude/rules/general.md", plain_md).unwrap();
    assert!(plain_doc.globs.is_empty());
    assert!(!plain_doc.always_apply);
    assert!(plain_doc.body.contains("Do not leak secrets."));
    assert!(!plain_doc.matches_path("src/main.rs"));
}

#[test]
fn unclosed_frontmatter_returns_error() {
    let broken = "---\nglobs: *.rs\nmissing closing delimiter";
    assert!(parse_rule_doc(".cursor/rules/broken.mdc", broken).is_err());
}

#[test]
fn load_workspace_rules_matches_deterministically_and_rejects_symlink_escape() {
    let outer = tempdir().unwrap();
    let ws = outer.path().join("workspace");
    let cursor_dir = ws.join(".cursor/rules");
    let claude_dir = ws.join(".claude/rules/nested");
    fs::create_dir_all(&cursor_dir).unwrap();
    fs::create_dir_all(&claude_dir).unwrap();

    fs::write(
        cursor_dir.join("b_rust.mdc"),
        "---\nglobs: \"crates/**/*.rs\"\n---\nCheck unsafe forbid.\n",
    )
    .unwrap();
    fs::write(
        cursor_dir.join("a_always.mdc"),
        "---\nalwaysApply: true\n---\nAlways active.\n",
    )
    .unwrap();
    fs::write(
        claude_dir.join("sol.md"),
        "---\npaths:\n  - \"*.sol\"\n---\nSolidity rule.\n",
    )
    .unwrap();
    // Malformed rule should be skipped gracefully rather than crashing loader.
    fs::write(cursor_dir.join("bad.mdc"), "---\nglobs: *.rs\nunclosed").unwrap();

    // Symlink pointing outside workspace must be rejected!
    let secret = outer.path().join("outside_secret.mdc");
    fs::write(&secret, "---\nalwaysApply: true\n---\nEVIL_ESCAPE\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, cursor_dir.join("escape.mdc")).unwrap();

    let rules: Vec<RuleDoc> = load_workspace_rules(&ws);
    assert_eq!(rules.len(), 3);
    assert!(rules.iter().all(|r| !r.body.contains("EVIL_ESCAPE")));

    // Deterministic sorted order by source_path
    let paths: Vec<String> = rules
        .iter()
        .map(|r| r.source_path.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(
        paths,
        vec![
            ".claude/rules/nested/sol.md",
            ".cursor/rules/a_always.mdc",
            ".cursor/rules/b_rust.mdc",
        ]
    );

    let rs_hits = match_rules_for_path(&rules, r".\crates\tools\src\lib.rs");
    assert_eq!(rs_hits.len(), 2);
    assert!(rs_hits.iter().any(|r| r.body.contains("Always active")));
    assert!(rs_hits.iter().any(|r| r.body.contains("Check unsafe forbid")));

    let sol_hits = match_rules_for_path(&rules, "contracts/Vault.sol");
    assert_eq!(sol_hits.len(), 2);
    assert!(sol_hits.iter().any(|r| r.body.contains("Solidity rule")));

    // Workspace-relative normalization checks
    let abs_inside = ws.join("crates/tools/src/lib.rs");
    assert_eq!(
        normalize_workspace_rel_path(&ws, &abs_inside).as_deref(),
        Some("crates/tools/src/lib.rs")
    );
    assert_eq!(
        normalize_workspace_rel_path(&ws, Path::new("../outside")),
        None
    );
    assert_eq!(
        normalize_workspace_rel_path(&ws, &secret),
        None
    );
}

#[test]
fn load_workspace_rules_and_match_brace_alternation_globs() {
    let ws = tempdir().unwrap();
    let cursor_dir = ws.path().join(".cursor/rules");
    let claude_dir = ws.path().join(".claude/rules");
    fs::create_dir_all(&cursor_dir).unwrap();
    fs::create_dir_all(&claude_dir).unwrap();

    // 1. Unquoted scalar brace glob
    fs::write(
        cursor_dir.join("01_python_unquoted.mdc"),
        "---\nglobs: **/*.{py,pyi}\n---\nPython typing rule.\n",
    )
    .unwrap();

    // 2. Quoted scalar brace glob combined with comma-separated pattern
    fs::write(
        cursor_dir.join("02_ts_quoted_comma.mdc"),
        "---\nglobs: \"**/*.{ts,tsx}, docs/*.md\"\n---\nTS and docs rule.\n",
    )
    .unwrap();

    // 3. Unquoted scalar brace glob combined with comma-separated pattern
    fs::write(
        cursor_dir.join("03_ts_unquoted_comma.mdc"),
        "---\nglobs: **/*.{mts,cts}, notes/*.txt\n---\nModule TS and notes rule.\n",
    )
    .unwrap();

    // 4. YAML sequence using `paths` with brace alternation
    fs::write(
        claude_dir.join("04_c_paths.md"),
        "---\npaths:\n  - \"src/**/*.{c,h}\"\n---\nC header rule.\n",
    )
    .unwrap();

    let rules = load_workspace_rules(ws.path());
    assert_eq!(rules.len(), 4);

    // Match .pyi
    let pyi_hits = match_rules_for_path(&rules, "pkg/stubs/mod.pyi");
    assert_eq!(pyi_hits.len(), 1);
    assert!(pyi_hits[0].body.contains("Python typing rule"));

    // Match .tsx
    let tsx_hits = match_rules_for_path(&rules, "web/App.tsx");
    assert_eq!(tsx_hits.len(), 1);
    assert!(tsx_hits[0].body.contains("TS and docs rule"));

    // Match docs/a.md
    let docs_hits = match_rules_for_path(&rules, "docs/a.md");
    assert_eq!(docs_hits.len(), 1);
    assert!(docs_hits[0].body.contains("TS and docs rule"));

    // Match .cts and notes/todo.txt from unquoted multi-glob
    let cts_hits = match_rules_for_path(&rules, "src/index.cts");
    assert_eq!(cts_hits.len(), 1);
    assert!(cts_hits[0].body.contains("Module TS and notes rule"));
    let notes_hits = match_rules_for_path(&rules, "notes/todo.txt");
    assert_eq!(notes_hits.len(), 1);
    assert!(notes_hits[0].body.contains("Module TS and notes rule"));

    // Match .h under src/**
    let h_hits = match_rules_for_path(&rules, "src/include/core.h");
    assert_eq!(h_hits.len(), 1);
    assert!(h_hits[0].body.contains("C header rule"));

    // Reject non-matching paths
    assert!(match_rules_for_path(&rules, "include/core.h").is_empty());
    assert!(match_rules_for_path(&rules, "src/main.rs").is_empty());
    assert!(match_rules_for_path(&rules, "README.md").is_empty());
    assert!(match_rules_for_path(&rules, "docs/a.txt").is_empty());
}
