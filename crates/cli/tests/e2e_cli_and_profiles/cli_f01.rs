use super::*;

// ============================================================================
// F01: CLI Surface, Help & Exit Semantics (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f01_top_level_help_lists_all_subcommands() {
    let dir = TestDir::new("f01_help");
    let out = HarnessCmd::new(&dir).arg("--help").run();
    assert!(out.success, "--help failed: {}", out.stderr);
    for sub in ["run", "chat", "recommend", "replay", "tree", "agents", "bb", "bb-mcp", "eval"] {
        assert!(
            out.stdout.contains(sub),
            "top-level --help missing subcommand '{sub}':\n{}",
            out.stdout
        );
    }
}

#[test]
fn t1_f01_subcommand_help_run_and_bb() {
    let dir = TestDir::new("f01_sub_help");
    let run_help = HarnessCmd::new(&dir).args(["run", "--help"]).run();
    assert!(run_help.success);
    assert!(run_help.stdout.contains("--profile"));
    assert!(run_help.stdout.contains("--prompt"));

    let bb_help = HarnessCmd::new(&dir).args(["bb", "--help"]).run();
    assert!(bb_help.success);
    for op in ["read", "write", "claim", "release", "list"] {
        assert!(bb_help.stdout.contains(op), "bb --help missing '{op}'");
    }
}

#[test]
fn t1_f01_agents_subcommand_lists_executors() {
    let dir = TestDir::new("f01_agents");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--json"])
        .run_json();
    let executors = val
        .get("executors")
        .or_else(|| val.get("agents"))
        .and_then(Value::as_array)
        .expect("agents JSON should expose executors array");
    assert!(
        executors.iter().any(|e| {
            e.get("kind").and_then(Value::as_str) == Some("native")
                || e.pointer("/executor_kind/kind").and_then(Value::as_str) == Some("native")
        }),
        "expected native executor in agents output: {val}"
    );
}

#[test]
fn t1_f01_recommend_json_output_valid() {
    let dir = TestDir::new("f01_recommend");
    let (_, val) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Refactor parser module and run cargo test",
            "--mode",
            "deterministic",
            "--json",
        ])
        .run_json();
    assert!(val.get("topology").is_some(), "missing topology: {val}");
    assert!(val.get("diagnostics").is_some(), "missing 4D diagnostics: {val}");
    assert!(val.get("scenario_profile").is_some(), "missing scenario_profile: {val}");
}

#[test]
fn t1_f01_bb_list_empty_store_succeeds() {
    let dir = TestDir::new("f01_bb_empty");
    let store = dir.child("bb.jsonl");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["bb", "list", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--json"])
        .run_json();
    let entries = val
        .get("entries")
        .and_then(Value::as_array)
        .expect("bb list JSON should return entries array");
    assert!(entries.is_empty());
}

#[test]
fn t2_f01_unknown_subcommand_exits_nonzero() {
    let dir = TestDir::new("f01_unknown_cmd");
    let out = HarnessCmd::new(&dir).arg("nonexistent-subcommand").run();
    assert_failure_diagnostic(&out, "unknown subcommand must fail");
}

#[test]
fn t2_f01_missing_required_arg_exits_nonzero() {
    let dir = TestDir::new("f01_missing_arg");
    let out = HarnessCmd::new(&dir).args(["bb", "read"]).run();
    assert_failure_diagnostic(&out, "bb read without --store/--key must fail");
}

#[test]
fn t2_f01_invalid_profile_name_exits_nonzero() {
    let dir = TestDir::new("f01_bad_profile");
    let script = MockScriptBuilder::new().push_text("worker", "done").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "does-not-exist-xyz", "--prompt", "hi", "--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "unknown scenario profile must fail closed");
}

#[test]
fn t2_f01_nonexistent_workdir_fails_closed() {
    let dir = TestDir::new("f01_bad_workdir");
    let missing = dir.child("no_such_dir");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--prompt", "hi", "--workdir"])
        .arg(&missing)
        .arg("--mock-script")
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "nonexistent --workdir must fail closed");
}

#[test]
fn t2_f01_offline_env_blocks_live_llm_without_mock_script() {
    let dir = TestDir::new("f01_offline_no_mock");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--prompt", "hello", "--workdir"])
        .arg(dir.path())
        .run();
    assert_failure_diagnostic(
        &out,
        "offline run without API key or --mock-script must fail rather than attempt live HTTP",
    );
}

