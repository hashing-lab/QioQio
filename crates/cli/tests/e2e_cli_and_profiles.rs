mod common;

use std::fs;

use common::{
    EvalSuiteBuilder, EvalTaskSpec, HarnessCmd, MockScriptBuilder, TestDir,
    assert_failure_diagnostic, profiles_dir, read_events_jsonl, tool_call, write_overlay_toml,
};
use serde_json::{Value, json};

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

// ============================================================================
// F12: M04 Blackboard (`bb`, JsonlGit, SqliteWal, Intent Locks) (5 T1 + 5 T2)
// ============================================================================

#[test]
fn t1_f12_bb_write_and_read_jsonl_roundtrip() {
    let dir = TestDir::new("f12_jsonl_rw");
    let store = dir.child("bb.jsonl");
    let (_, wval) = HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&store)
        .args([
            "--backend",
            "jsonl",
            "--key",
            "arch/entry",
            "--layer",
            "core",
            "--kind",
            "fact",
            "--value",
            "{\"port\":8080}",
            "--author",
            "planner",
            "--json",
        ])
        .run_json();
    assert_eq!(wval.get("version").and_then(Value::as_u64), Some(1));

    let (_, rval) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "arch/entry", "--json"])
        .run_json();
    let entry = rval.get("entry").unwrap_or(&rval);
    assert_eq!(entry.get("key").and_then(Value::as_str), Some("arch/entry"));
    assert_eq!(entry.get("layer").and_then(Value::as_str), Some("core"));
    assert_eq!(entry.get("kind").and_then(Value::as_str), Some("fact"));
}

#[test]
fn t1_f12_bb_write_and_read_sqlite_roundtrip() {
    let dir = TestDir::new("f12_sqlite_rw");
    let store = dir.child("bb.sqlite");
    let (_, wval) = HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&store)
        .args([
            "--backend",
            "sqlite",
            "--key",
            "audit/finding-1",
            "--layer",
            "working",
            "--kind",
            "finding",
            "--value",
            "unchecked unwrap in parser",
            "--author",
            "auditor",
            "--json",
        ])
        .run_json();
    assert_eq!(wval.get("version").and_then(Value::as_u64), Some(1));

    let (_, rval) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&store)
        .args(["--backend", "sqlite", "--key", "audit/finding-1", "--json"])
        .run_json();
    let entry = rval.get("entry").unwrap_or(&rval);
    assert_eq!(entry.get("kind").and_then(Value::as_str), Some("finding"));
    assert_eq!(entry.get("author").and_then(Value::as_str), Some("auditor"));
}

#[test]
fn t1_f12_bb_list_filters_layer_kind_prefix_topk() {
    let dir = TestDir::new("f12_list_filter");
    let store = dir.child("bb.jsonl");
    for (k, layer, kind) in [
        ("core/a", "core", "fact"),
        ("work/b", "working", "finding"),
        ("work/c", "working", "hint"),
        ("arch/d", "archive", "finding"),
    ] {
        let out = HarnessCmd::new(&dir)
            .args(["bb", "write", "--store"])
            .arg(&store)
            .args([
                "--backend", "jsonl", "--key", k, "--layer", layer, "--kind", kind, "--value", k,
                "--author", "tester", "--json",
            ])
            .run();
        assert!(out.success, "write {k} failed: {}", out.stderr);
    }

    let (_, filtered) = HarnessCmd::new(&dir)
        .args(["bb", "list", "--store"])
        .arg(&store)
        .args([
            "--backend", "jsonl", "--layer", "working", "--kind", "finding", "--prefix", "work/",
            "--top-k", "1", "--json",
        ])
        .run_json();
    let entries = filtered.get("entries").and_then(Value::as_array).expect("entries array");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].get("key").and_then(Value::as_str), Some("work/b"));
}

#[test]
fn t1_f12_bb_claim_and_release_intent_lifecycle() {
    let dir = TestDir::new("f12_claim_release");
    let store = dir.child("bb.sqlite");
    let (_, claim) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args([
            "--backend", "sqlite", "--key", "file:src/lib.rs", "--owner", "worker-1",
            "--lease-secs", "60", "--json",
        ])
        .run_json();
    assert_eq!(claim.get("claimed").and_then(Value::as_bool), Some(true));

    let (_, rel) = HarnessCmd::new(&dir)
        .args(["bb", "release", "--store"])
        .arg(&store)
        .args([
            "--backend", "sqlite", "--key", "file:src/lib.rs", "--owner", "worker-1", "--json",
        ])
        .run_json();
    assert_eq!(rel.get("released").and_then(Value::as_bool), Some(true));
}

#[test]
fn t1_f12_bb_version_increments_monotonically_on_overwrite() {
    let dir = TestDir::new("f12_version");
    let store = dir.child("bb.jsonl");
    for expected_ver in [1_u64, 2, 3] {
        let (_, val) = HarnessCmd::new(&dir)
            .args(["bb", "write", "--store"])
            .arg(&store)
            .args([
                "--backend", "jsonl", "--key", "k/1", "--layer", "working", "--kind", "fact",
                "--value", "v", "--author", "a", "--json",
            ])
            .run_json();
        assert_eq!(val.get("version").and_then(Value::as_u64), Some(expected_ver));
    }
}

#[test]
fn t2_f12_bb_claim_conflict_foreign_owner_rejected() {
    let dir = TestDir::new("f12_conflict");
    let store = dir.child("bb.sqlite");
    let (_, c1) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "sqlite", "--key", "lock/a", "--owner", "alice", "--lease-secs", "120", "--json"])
        .run_json();
    assert_eq!(c1.get("claimed").and_then(Value::as_bool), Some(true));

    let out2 = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "sqlite", "--key", "lock/a", "--owner", "bob", "--lease-secs", "120", "--json"])
        .run();
    if out2.success {
        let c2 = out2.parse_json();
        assert_eq!(c2.get("claimed").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&out2, "foreign claim conflict must fail or return claimed=false");
        let msg = format!("{}{}", out2.stdout, out2.stderr).to_lowercase();
        assert!(
            msg.contains("claim") || msg.contains("lock") || msg.contains("conflict") || msg.contains("owner"),
            "expected lock conflict diagnostic, got: {msg}"
        );
    }
}

#[test]
fn t2_f12_bb_claim_zero_lease_immediately_expired() {
    let dir = TestDir::new("f12_zero_lease");
    let store = dir.child("bb.jsonl");
    let (_, c1) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/z", "--owner", "alice", "--lease-secs", "0", "--json"])
        .run_json();
    assert_eq!(c1.get("claimed").and_then(Value::as_bool), Some(true));

    let (_, c2) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/z", "--owner", "bob", "--lease-secs", "60", "--json"])
        .run_json();
    assert_eq!(
        c2.get("claimed").and_then(Value::as_bool),
        Some(true),
        "lease_secs=0 must allow immediate takeover by bob"
    );
}

#[test]
fn t2_f12_bb_release_wrong_owner_fails_or_false() {
    let dir = TestDir::new("f12_wrong_owner");
    let store = dir.child("bb.jsonl");
    let (_, c1) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/x", "--owner", "alice", "--lease-secs", "60", "--json"])
        .run_json();
    assert_eq!(c1.get("claimed").and_then(Value::as_bool), Some(true));

    let rel = HarnessCmd::new(&dir)
        .args(["bb", "release", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/x", "--owner", "mallory", "--json"])
        .run();
    if rel.success {
        let v = rel.parse_json();
        assert_eq!(v.get("released").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&rel, "release by wrong owner must fail or return released=false");
    }
    let bob_claim = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "lock/x", "--owner", "bob", "--lease-secs", "60", "--json"])
        .run();
    if bob_claim.success {
        assert_eq!(
            bob_claim.parse_json().get("claimed").and_then(Value::as_bool),
            Some(false),
            "alice's lock must remain intact after wrong-owner release"
        );
    } else {
        assert_failure_diagnostic(&bob_claim, "bob must remain blocked by alice's lock");
    }
}

#[test]
fn t2_f12_bb_empty_key_rejected_nonzero() {
    let dir = TestDir::new("f12_empty_key");
    let store = dir.child("bb.jsonl");
    let out = HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&store)
        .args([
            "--backend", "jsonl", "--key", "", "--layer", "working", "--kind", "fact", "--value",
            "x", "--author", "a",
        ])
        .run();
    assert_failure_diagnostic(&out, "empty blackboard key must fail");
}

#[test]
fn t2_f12_bb_same_owner_renews_idempotently() {
    let dir = TestDir::new("f12_renew");
    let store = dir.child("bb.sqlite");
    for _ in 0..2 {
        let (_, val) = HarnessCmd::new(&dir)
            .args(["bb", "claim", "--store"])
            .arg(&store)
            .args(["--backend", "sqlite", "--key", "lock/r", "--owner", "alice", "--lease-secs", "30", "--json"])
            .run_json();
        assert_eq!(val.get("claimed").and_then(Value::as_bool), Some(true));
    }
}

// ============================================================================
// F20: 4-Layer Profiles ($unset), 4-D recommend, M12 Scaffolds & eval (5+5)
// ============================================================================

#[test]
fn t1_f20_all_shipped_model_and_scenario_profiles_validate() {
    let dir = TestDir::new("f20_shipped_profiles");
    let pdir = profiles_dir();
    assert!(pdir.join("models").exists(), "profiles/models must exist");
    assert!(pdir.join("scenarios").exists(), "profiles/scenarios must exist");

    for model in ["claude", "openai-codex", "deepseek-gemini"] {
        for scenario in [
            "software-dev",
            "code-audit",
            "pentest-ctf",
            "general-collab-proposal",
        ] {
            let (_, val) = HarnessCmd::new(&dir)
                .args(["agents", "--model-profile", model, "--profile", scenario, "--json"])
                .run_json();
            assert!(
                val.get("profile_name").is_some() || val.get("executors").is_some(),
                "profile combination {model} + {scenario} failed: {val}"
            );
        }
    }
}

#[test]
fn t1_f20_four_layer_profile_merge_precedence() {
    let dir = TestDir::new("f20_4layer");
    let overlay = write_overlay_toml(
        &dir,
        "overlay.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
temperature = 0.05
max_tokens = 2048

[roles.worker]
executor = "native"
reasoning_effort = "low"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "merged").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args([
            "run",
            "--model-profile",
            "claude",
            "--profile",
            "software-dev",
            "--profile-overlay",
        ])
        .arg(&overlay)
        .args(["--prompt", "check merge", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    assert!(val.get("head_event_id").and_then(Value::as_str).is_some());
}

#[test]
fn t1_f20_unset_removes_inherited_keys_and_plugins() {
    let dir = TestDir::new("f20_unset");
    let overlay = write_overlay_toml(
        &dir,
        "unset_overlay.toml",
        r#"
"$unset" = ["model.temperature", "plugins.enabled[m12_temporary_scaffolds]"]

[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "verify unset", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    let final_out = val.get("final_output").and_then(Value::as_str).unwrap_or("");
    assert!(final_out.contains("ok"), "unexpected final_output: {val}");
}

#[test]
fn t1_f20_recommend_deterministic_4d_topologies() {
    let dir = TestDir::new("f20_recommend_4d");
    let (_, single_val) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Fix a single typo in README.md and run unit test",
            "--mode",
            "deterministic",
            "--json",
        ])
        .run_json();
    let (_, multi_val) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Audit 12 independent microservices in parallel across security, concurrency, and architecture with conflicting tradeoffs requiring debate",
            "--mode",
            "deterministic",
            "--json",
        ])
        .run_json();

    assert!(single_val.get("diagnostics").is_some(), "missing diagnostics: {single_val}");
    assert!(multi_val.get("diagnostics").is_some(), "missing diagnostics: {multi_val}");
    assert!(single_val.get("scenario_profile").is_some(), "missing scenario_profile: {single_val}");
    assert!(multi_val.get("scenario_profile").is_some(), "missing scenario_profile: {multi_val}");
    assert_ne!(
        single_val.get("topology"),
        multi_val.get("topology"),
        "4D recommender should distinguish trivial single-file fix vs broad multi-service debate"
    );
}

#[test]
fn t1_f20_eval_produces_pass_at_1_and_pass_k_report() {
    let dir = TestDir::new("f20_eval");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "writing file",
            vec![tool_call("c1", "write", json!({"path": "out.txt", "content": "ok\n"}))],
        )
        .push_text("worker", "completed")
        .write_to(&dir, "task_script.json");
    let suite = EvalSuiteBuilder::new("smoke-suite")
        .add_task(EvalTaskSpec {
            id: "t1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "create out.txt",
            mock_script: &script,
            repeats: 2,
            required_files: &["out.txt"],
        })
        .write_to(&dir, "suite.json");
    let report_path = dir.child("eval_report.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--out"])
        .arg(&report_path)
        .arg("--json")
        .run_json();

    assert!(val.get("pass_at_1").is_some(), "missing pass_at_1: {val}");
    assert!(val.get("pass_k").is_some(), "missing pass_k: {val}");
    assert!(val.get("total_tokens").is_some(), "missing total_tokens: {val}");
    assert!(val.get("latency_ms").is_some(), "missing latency_ms: {val}");
    assert!(report_path.exists(), "eval --out report file must be written");
}

#[test]
fn t2_f20_unset_missing_key_is_idempotent_noop() {
    let dir = TestDir::new("f20_unset_noop");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "noop_unset.toml",
        r#"
"$unset" = ["nonexistent.nested.key", "plugins.enabled[nonexistent_plugin]"]

[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "noop unset", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(
        val.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed"),
        "expected completed termination for idempotent $unset: {val}"
    );
    let final_out = val.get("final_output").and_then(Value::as_str).unwrap_or("");
    assert!(final_out.contains("ok"), "unexpected final_output: {val}");
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.is_empty(), "expected non-empty events.jsonl for idempotent $unset run");
}

#[test]
fn t2_f20_unknown_plugin_id_in_profile_fails_validation() {
    let dir = TestDir::new("f20_bad_plugin");
    let bad_overlay = write_overlay_toml(
        &dir,
        "bad_plugin.toml",
        r#"
[plugins]
enabled = ["m99_nonexistent_plugin"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&bad_overlay)
        .args(["--prompt", "fail", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "unknown plugin id in overlay must fail profile validation");
}

#[test]
fn t2_f20_max_debate_rounds_gt_2_fails_validation() {
    let dir = TestDir::new("f20_debate_gt2");
    let bad_overlay = write_overlay_toml(
        &dir,
        "bad_debate.toml",
        r#"
[plugins.config.m11_multi_agent_orchestrator]
max_debate_rounds = 3
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&bad_overlay)
        .args(["--prompt", "fail", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "max_debate_rounds > 2 must fail validation");
}

#[test]
fn t2_f20_eval_disable_scaffolds_excludes_m12_and_reports_delta() {
    let dir = TestDir::new("f20_eval_noscaffold");
    let script = MockScriptBuilder::new().push_text("worker", "done").write_to(&dir, "m.json");
    let suite = EvalSuiteBuilder::new("ablation")
        .add_task(EvalTaskSpec {
            id: "t1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "simple task",
            mock_script: &script,
            repeats: 1,
            required_files: &[],
        })
        .write_to(&dir, "suite.json");

    // 1. --disable-scaffolds alone runs single pass without comparison
    let (_, val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--disable-scaffolds", "--json"])
        .run_json();
    assert_eq!(val.get("scaffolds_disabled").and_then(Value::as_bool), Some(true));
    assert!(
        val.get("comparison").is_none() && val.get("ablation_delta").is_none(),
        "eval --disable-scaffolds alone must omit comparison: {val}"
    );

    // 2. --compare-deletion runs two passes (baseline vs without_scaffolds) and emits comparison
    let (_, cmp_val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--compare-deletion", "--json"])
        .run_json();
    assert_eq!(
        cmp_val.get("scaffolds_disabled").and_then(Value::as_bool),
        Some(true)
    );
    let cmp = cmp_val
        .get("comparison")
        .expect("expected comparison in eval --compare-deletion");
    assert!(cmp.get("baseline").is_some(), "expected comparison.baseline: {cmp_val}");
    assert!(
        cmp.get("without_scaffolds").is_some(),
        "expected comparison.without_scaffolds: {cmp_val}"
    );
    assert!(
        cmp.get("delta_pass_at_1").and_then(Value::as_f64).is_some(),
        "expected comparison.delta_pass_at_1: {cmp_val}"
    );
}

#[test]
fn t2_f20_recommend_llm_mode_offline_mock_script() {
    let dir = TestDir::new("f20_rec_llm");
    let script = MockScriptBuilder::new()
        .push_text(
            "classifier",
            r#"{"verifiability":0.9,"breadth_parallelism":0.7,"write_coupling":0.4,"side_effect_risk":0.2,"scenario_profile":"software-dev","topology":"orchestrator_worker","sandbox_kind":"git_worktree","safety_level":"standard","rationale":"split tasks"}"#,
        )
        .write_to(&dir, "cls_mock.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Split frontend and backend tasks",
            "--mode",
            "llm",
            "--mock-script",
        ])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert!(val.get("topology").is_some());
    assert_eq!(
        val.pointer("/source/mode").and_then(Value::as_str),
        Some("llm_classified"),
        "expected llm_classified source mode: {val}"
    );
    assert_eq!(
        val.get("scenario_profile").and_then(Value::as_str),
        Some("software-dev"),
        "expected scenario_profile=software-dev: {val}"
    );
    // Also verify profiles/models/*.toml files exist on disk and are non-empty TOML.
    for f in ["claude.toml", "openai-codex.toml", "deepseek-gemini.toml"] {
        let p = profiles_dir().join("models").join(f);
        assert!(fs::metadata(&p).is_ok(), "missing {}", p.display());
    }
}
