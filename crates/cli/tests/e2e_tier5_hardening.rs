mod common;

use common::{
    EvalSuiteBuilder, EvalTaskSpec, HarnessCmd, MockScriptBuilder, TestDir,
    assert_failure_diagnostic, count_payload_type, line_hash, mock_acp_agent_path,
    read_events_jsonl, tool_call, write_overlay_toml,
};
use serde_json::{Value, json};

fn git_stdout(cwd: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_clean_worktrees_and_branches(repo: &std::path::Path) {
    let wt = git_stdout(repo, &["worktree", "list", "--porcelain"]);
    let wt_count = wt.lines().filter(|l| l.starts_with("worktree ")).count();
    assert_eq!(wt_count, 1, "leaked git worktree(s):\n{wt}");

    let branches = git_stdout(repo, &["branch", "--list", "qioqio/*"]);
    assert!(
        branches.trim().is_empty(),
        "leaked qioqio/* branches:\n{branches}"
    );

    let wt_dir = repo.join(".qioqio-worktrees");
    if wt_dir.exists() {
        let entries: Vec<_> = std::fs::read_dir(&wt_dir)
            .expect("read .qioqio-worktrees")
            .collect();
        assert!(
            entries.is_empty(),
            ".qioqio-worktrees must be empty, found {} entries",
            entries.len()
        );
    }
}

#[path = "e2e_tier5_hardening/worktree_writable_paths.rs"]
mod worktree_writable_paths;
#[path = "e2e_tier5_hardening/compaction_eval_teardown.rs"]
mod compaction_eval_teardown;
