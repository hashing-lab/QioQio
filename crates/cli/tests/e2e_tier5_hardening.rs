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

#[test]
fn m02_cli_quarantine_keeps_launch_directory_skills_out_of_catalog() {
    let dir = TestDir::new("m02_workspace_skill_quarantine");
    dir.write_file(
        "skills/smart-contract-audit/SKILL.md",
        "---\nname: workspace-only\ndescription: Workspace test fixture\n---\nWorkspace body\n",
    );
    let overlay = dir.write_file(
        "quarantine.toml",
        "[plugins.config.m02_progressive_skills]\nquarantine_workspace_skills = true\n\
         [roles.worker]\nvisible_tools = [\"skill_load\"]\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "load-workspace-skill",
                "skill_load",
                json!({"name": "workspace-only"}),
            )],
        )
        .push_text("worker", "Done")
        .write_to(&dir, "mock.json");
    let session = dir.path().join("session");
    let output = HarnessCmd::new(&dir)
        .env_remove("QIOQIO_SKILLS_DIR")
        .args(["run", "--prompt", "Check skill isolation", "--profile-overlay"])
        .arg(overlay)
        .arg("--mock-script")
        .arg(mock)
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&session)
        .run();
    assert!(output.success, "{}\n{}", output.stdout, output.stderr);

    let events = read_events_jsonl(&session.join("events.jsonl"));
    assert!(
        events.iter().any(|event| {
            event.pointer("/payload/call_id").and_then(Value::as_str) == Some("load-workspace-skill")
                && event.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
                && event.pointer("/payload/output/content").and_then(Value::as_str)
                    == Some("skill 'workspace-only' not found in catalog")
        }),
        "{events:?}"
    );
}

#[test]
fn m02_cli_forced_contract_blocks_shell_dispatch() {
    let dir = TestDir::new("m02_shell_contract");
    let workspace = dir.mkdir("workspace");
    let (frontmatter, _) = qioqio_plugins::m02_progressive_skills::parse_skill_md(include_str!(
        "../../../skills/cyber/SKILL.md"
    ))
    .unwrap();
    let command_patterns = serde_json::to_string(&frontmatter.forbid_cmd_regex).unwrap();
    dir.write_file(
        "trusted-skills/shell-guard/SKILL.md",
        &format!(
            "---\nname: shell-guard\ndescription: Test shell guard\nforbid_cmd_regex: {command_patterns}\n---\nShell guard\n"
        ),
    );
    let overlay = dir.write_file(
        "shell_guard.toml",
        "[plugins.config.m02_progressive_skills]\nquarantine_workspace_skills = true\n\
         force_enable = [\"shell-guard\"]\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "blocked-shell",
                "bash_pty",
                json!({"command": "gdb", "timeout_ms": 100}),
            )],
        )
        .push_text("worker", "Done")
        .write_to(&dir, "mock.json");
    let session = dir.path().join("session");
    let output = HarnessCmd::new(&dir)
        .env("QIOQIO_SKILLS_DIR", "trusted-skills")
        .args(["run", "--prompt", "Check shell guard", "--profile-overlay"])
        .arg(overlay)
        .arg("--mock-script")
        .arg(mock)
        .arg("--workdir")
        .arg(workspace)
        .arg("--session-dir")
        .arg(&session)
        .run();
    assert!(output.success, "{}\n{}", output.stdout, output.stderr);

    let events = read_events_jsonl(&session.join("events.jsonl"));
    assert!(
        events.iter().any(|event| {
            event.pointer("/payload/call_id").and_then(Value::as_str) == Some("blocked-shell")
                && event.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
                && event
                    .pointer("/payload/output/content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| content.contains("[M02 Skill Contract Block: skill='shell-guard']"))
        }),
        "{events:?}"
    );
}

#[path = "e2e_tier5_hardening/worktree_writable_paths.rs"]
mod worktree_writable_paths;
#[path = "e2e_tier5_hardening/compaction_eval_teardown.rs"]
mod compaction_eval_teardown;
