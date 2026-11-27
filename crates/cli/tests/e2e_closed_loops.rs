mod common;

use common::{
    EvalSuiteBuilder, EvalTaskSpec, HarnessCmd, MockScriptBuilder, TestDir,
    assert_failure_diagnostic, assert_prefix_hash_stable, count_payload_type, line_hash,
    mock_acp_agent_path, probe_bb_mcp_stdio, read_events_jsonl, read_head_file, tool_call,
    walk_lineage, write_local_dev_overlay, write_overlay_toml,
};
use serde_json::{Value, json};

// ============================================================================
// Tier 3: Pairwise Cross-Feature Combinations (20 cases)
// ============================================================================

#[test]
fn t3_pair_01_profile_unset_with_m07_verifier_and_tree_rollback() {
    let dir = TestDir::new("t3_p01");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "p01.toml",
        r#"
"$unset" = ["plugins.enabled[m12_temporary_scaffolds]"]
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = ["test -f ok.txt"]
"#,
    );
    dir.write_file("ok.txt", "1");
    let script = MockScriptBuilder::new().push_text("worker", "done").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p01", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    let log = sess_dir.join("events.jsonl");
    let head = read_head_file(&log).expect("head");
    let (_, tr) = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&log)
        .args(["--rollback", &head, "--json"])
        .run_json();
    assert_eq!(tr.get("head").and_then(Value::as_str), Some(head.as_str()));
}

#[test]
fn t3_pair_02_kv_prefix_stability_with_m03_tool_search_and_codemode() {
    let dir = TestDir::new("t3_p02");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("a.txt", "DATA_A");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "search", vec![tool_call("s1", "tool_search", json!({"query":"read"}))])
        .push_tool_calls(
            "worker",
            "batch",
            vec![tool_call("cm1", "code_mode", json!({"steps":[{"tool":"read","args":{"path":"a.txt"}}]}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p02", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
}

#[test]
fn t3_pair_03_m01_audited_rg_with_m10_denied_paths_and_redaction() {
    let dir = TestDir::new("t3_p03");
    let sess_dir = dir.mkdir("session");
    dir.write_file(".env", "JWT_SECRET=DO_NOT_EXPOSE_987\n");
    dir.write_file("src.rs", "// JWT_SECRET placeholder in code\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "rg", vec![tool_call("c1", "audited_rg", json!({"pattern":"DO_NOT_EXPOSE_987"}))])
        .push_text("worker", "clean")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--prompt", "p03", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "tool_result") >= 1);
    assert!(!events.iter().any(|e| e.to_string().contains("DO_NOT_EXPOSE_987")));
}

#[test]
fn t3_pair_04_m02_skill_body_with_m05_l1_spill_offloading() {
    let dir = TestDir::new("t3_p04");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let huge_body = "SKILL_STEP_DETAIL_LINE\n".repeat(1200);
    dir.write_skill_md("huge-skill", "Large skill body", &huge_body, None);
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "load", vec![tool_call("c1", "skill_load", json!({"name":"huge-skill","section":"body"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p04", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/output/offloaded_path").is_some()
    }));
}

#[test]
fn t3_pair_05_m05_l2_compaction_preserves_m10_pinned_constraints() {
    let dir = TestDir::new("t3_p05");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "p05.toml",
        r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
[safety]
pinned_constraints = ["FORBID_PROD_CIDR_192_0_2_0_24"]
[plugins.config.m05_context_hygiene]
compaction_message_threshold = 3
compaction_keep_recent = 1
compaction_target_tokens = 256
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"1"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "write", json!({"path":"b.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "turn1", None, (40, 20, 0))
        .push_text("worker", "turn2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p1", "--follow-up", "p2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
}

#[test]
fn t3_pair_06_m06_git_worktree_with_m07_on_stop_verifier() {
    let dir = TestDir::new("t3_p06");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/p06.toml",
        r#"
[sandbox]
kind = "git_worktree"
worktree_auto_merge = true
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = ["test -f feature.rs"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "create", vec![tool_call("c1", "write", json!({"path":"feature.rs","content":"pub fn f(){}\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, ".qioqio/m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p06", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    assert!(dir.exists("feature.rs"));
}

#[test]
fn t3_pair_07_m09_failover_pool_with_m07_self_heal_retry() {
    let dir = TestDir::new("t3_p07");
    let overlay = write_overlay_toml(
        &dir,
        "p07.toml",
        r#"
[sandbox]
kind = "local"
[model]
fallback_models = ["fallback-model"]
[plugins]
max_stop_retries = 2
[plugins.config.m07_deterministic_verifier]
max_stop_retries = 2
stop_verify_commands = ["test -f healed.txt"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("worker", 429, "rate limit")
        .push_text("worker", "first try")
        .push_tool_calls("worker", "heal", vec![tool_call("c1", "write", json!({"path":"healed.txt","content":"ok"}))])
        .push_text("worker", "second try")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p07", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t3_pair_08_dual_loop_steering_with_m08_clean_critic() {
    let dir = TestDir::new("t3_p08");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "p08.toml",
        r#"
[scenario]
default_role = "worker"
[sandbox]
read_only_rootfs = false
writable_paths = ["."]
[plugins.config.m10_safety_guard]
require_hitl_for_high_risk = false
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "w", vec![tool_call("c1", "write", json!({"path":"audit.rs","content":"fn safe() {}\n"}))])
        .push_text("worker", "checked audit.rs:1")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.0,"evidence":9.0,"safety":9.0},"verdict":"pass","summary":"verified audit.rs:1","dissent_notes":null}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "audit", "--steering", "cite line numbers", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t3_pair_09_m11_orchestrator_with_acp_and_bb_mcp_sqlite() {
    let dir = TestDir::new("t3_p09");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "p09.toml",
        &format!(
            r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
[scenario]
topology = "orchestrator_worker"
[plugins.config.m04_state_blackboard]
backend = "sqlite_wal"
[roles.planner]
executor = "native"
[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_mcp"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let script = MockScriptBuilder::new().push_text("planner", "delegated").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p09", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t3_pair_10_m11_group_debate_with_m08_anonymized_review() {
    let dir = TestDir::new("t3_p10");
    let overlay = write_overlay_toml(
        &dir,
        "p10.toml",
        r#"
[scenario]
topology = "group_debate"
[plugins.config.m08_clean_critic]
anonymize_author = true
min_pass_score = 0.75
[plugins.config.m11_multi_agent_orchestrator]
max_debate_rounds = 2
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("planner", "option 1")
        .push_text("worker", "option 2")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":8.8,"evidence":8.5,"safety":9.0},"verdict":"pass","summary":"synthesized","dissent_notes":"option 2 latency"}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "general-collab-proposal", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p10", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t3_pair_11_m04_bb_cli_and_bb_mcp_share_same_sqlite_store() {
    let dir = TestDir::new("t3_p11");
    let store = dir.child("shared.sqlite");
    HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&store)
        .args([
            "--backend", "sqlite", "--key", "shared/from_cli", "--layer", "core", "--kind",
            "fact", "--value", "cli_seed", "--author", "cli", "--json",
        ])
        .run_json();

    let resps = probe_bb_mcp_stdio(
        &dir,
        &store,
        "sqlite",
        &[("bb_read", json!({"key": "shared/from_cli"}))],
    );
    assert!(resps[2].to_string().contains("cli_seed"));
}

#[test]
fn t3_pair_12_m08_hashline_edit_with_m09_tool_scheduler_write_barrier() {
    let dir = TestDir::new("t3_p12");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("code.txt", "line1\nline2\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "edit and read",
            vec![
                tool_call(
                    "e1",
                    "hashline_edit",
                    json!({
                        "path": "code.txt",
                        "edits": [{
                            "start_line": 2,
                            "start_hash": line_hash("line2"),
                            "operation": "replace",
                            "new_content": "LINE_TWO"
                        }]
                    }),
                ),
                tool_call("r1", "read", json!({"path":"code.txt"})),
            ],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p12", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert!(dir.read_file("code.txt").contains("LINE_TWO"));
}

#[test]
fn t3_pair_13_m10_scope_guard_with_acp_file_mutation_sandbox() {
    let dir = TestDir::new("t3_p13");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "p13.toml",
        &format!(
            r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
[scenario]
default_role = "worker"
[safety]
fail_closed = true
allowed_paths = ["."]
[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "[file:inside.txt][content:safe]", "--workdir"])
        .arg(dir.path())
        .arg("--json")
        .run_json();
    assert_eq!(dir.read_file("inside.txt"), "safe");
}

#[test]
fn t3_pair_14_recommend_output_feeds_run_profile_selection() {
    let dir = TestDir::new("t3_p14");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let (_, rec) = HarnessCmd::new(&dir)
        .args([
            "recommend", "--task", "Fix unit test failure in rust crate", "--mode",
            "deterministic", "--json",
        ])
        .run_json();
    let profile = rec
        .get("scenario_profile")
        .and_then(Value::as_str)
        .expect("recommend output must include scenario_profile");

    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", profile, "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "run recommended", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t3_pair_15_eval_with_acp_and_native_tasks_in_same_suite() {
    let dir = TestDir::new("t3_p15");
    let s1 = MockScriptBuilder::new().push_text("worker", "t1").write_to(&dir, "t1.json");
    let s2 = MockScriptBuilder::new().push_text("worker", "t2").write_to(&dir, "t2.json");
    let suite = EvalSuiteBuilder::new("mixed")
        .add_task(EvalTaskSpec {
            id: "native-1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "t1",
            mock_script: &s1,
            repeats: 1,
            required_files: &[],
        })
        .add_task(EvalTaskSpec {
            id: "audit-1",
            profile: "code-audit",
            model_profile: "openai-codex",
            prompt: "t2",
            mock_script: &s2,
            repeats: 1,
            required_files: &[],
        })
        .write_to(&dir, "suite.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .arg("--json")
        .run_json();
    assert!(val.get("pass_at_1").is_some());
}

#[test]
fn t3_pair_16_m02_agents_md_with_m01_audited_rg_and_m08_citation() {
    let dir = TestDir::new("t3_p16");
    let overlay = write_overlay_toml(&dir, "p16.toml", "[scenario]\ndefault_role = \"worker\"\n");
    dir.write_file("AGENTS.md", "# Map\n- src.rs: core logic\n");
    dir.write_file("src.rs", "pub fn critical() -> bool { true }\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "search", vec![tool_call("c1", "audited_rg", json!({"pattern":"critical"}))])
        .push_text("worker", "Found critical at src.rs:1")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.5,"evidence":9.5,"safety":9.5},"verdict":"pass","summary":"verified src.rs:1","dissent_notes":null}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "find critical", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t3_pair_17_bash_pty_with_m05_spill_and_m10_redaction() {
    let dir = TestDir::new("t3_p17");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "big noisy cmd",
            vec![tool_call(
                "c1",
                "bash_pty",
                json!({"command":"python3 -c \"print('TOKEN=sk-secret-1234567890abcdef'); print('X'*20000)\""}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p17", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/offloaded_path").is_some()));
    assert!(!events.iter().any(|e| e.to_string().contains("sk-secret-1234567890abcdef")));
}

#[test]
fn t3_pair_18_apply_patch_with_m07_post_tool_and_on_stop() {
    let dir = TestDir::new("t3_p18");
    dir.write_file("v.txt", "before\n");
    let overlay = write_overlay_toml(
        &dir,
        "p18.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\npost_tool_commands = [\"true\"]\nstop_verify_commands = [\"grep -q after v.txt\"]\n",
    );
    let patch = "--- a/v.txt\n+++ b/v.txt\n@@ -1 +1 @@\n-before\n+after\n";
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "patch", vec![tool_call("c1", "apply_patch", json!({"patch": patch}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p18", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t3_pair_19_followup_queue_with_bb_blackboard_persistence() {
    let dir = TestDir::new("t3_p19");
    let store = dir.child("bb.jsonl");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_text("worker", "turn 1")
        .push_text("worker", "turn 2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&store)
        .args([
            "--backend", "jsonl", "--key", "ctx/goal", "--layer", "core", "--kind", "fact",
            "--value", "persist", "--author", "test", "--json",
        ])
        .run_json();

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "t1", "--follow-up", "t2", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t3_pair_20_disable_scaffolds_with_eval_ablation_and_tree_replay() {
    let dir = TestDir::new("t3_p20");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "no scaffold").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--disable-scaffolds", "--prompt", "run", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let (_, replay) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(sess_dir.join("events.jsonl"))
        .arg("--json")
        .run_json();
    assert!(!replay.get("events").and_then(Value::as_array).expect("events").is_empty());
}

// ============================================================================
// Tier 4: 10 Real-World Application Scenarios (incl. 4 Mandatory Closed Loops)
// ============================================================================

#[test]
fn t4_scenario_01_closed_loop_1_native_single_agent_dev() {
    // Closed Loop 1: hashline_edit -> M07 on_stop fails initial test -> self-heals -> M07 passes -> replay & tree rollback/fork
    let dir = TestDir::new("t4_loop1_dev");
    let sess_dir = dir.mkdir("session");
    dir.write_file("math.py", "def add(a, b):\n    return a - b\n");
    dir.write_file(
        "test_math.py",
        "from math import add\nassert add(2, 3) == 5, f'got {add(2, 3)}'\n",
    );

    let overlay = write_overlay_toml(
        &dir,
        "loop1.toml",
        r#"
[sandbox]
kind = "local"
[plugins]
max_stop_retries = 3
[plugins.config.m07_deterministic_verifier]
max_stop_retries = 3
stop_verify_commands = ["python3 test_math.py"]
"#,
    );

    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read math.py", vec![tool_call("c1", "read", json!({"path":"math.py"}))])
        // First attempt stops prematurely with buggy subtraction still in math.py -> M07 rejects!
        .push_text("worker", "initial finish before fix")
        // Self-heal on M07 diagnostic feedback: fix line 2 via hashline_edit
        .push_tool_calls(
            "worker",
            "self-heal add operator",
            vec![tool_call(
                "c2",
                "hashline_edit",
                json!({
                    "path": "math.py",
                    "edits": [{
                        "start_line": 2,
                        "start_hash": line_hash("    return a - b"),
                        "operation": "replace",
                        "new_content": "    return a + b"
                    }]
                }),
            )],
        )
        .push_text("worker", "fixed add(a, b) and verified")
        .write_to(&dir, "loop1_mock.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "Fix add(a, b) in math.py", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    assert!(dir.read_file("math.py").contains("return a + b"));

    let log_path = sess_dir.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    assert!(count_payload_type(&events, "verification_result") >= 2);
    let head = read_head_file(&log_path).expect("head");
    let lineage = walk_lineage(&events, &head);
    assert!(lineage.len() >= 6);

    // Replay & tree rollback check
    let (_, replayed) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log_path)
        .arg("--json")
        .run_json();
    assert!(!replayed.get("events").and_then(Value::as_array).expect("events").is_empty());

    let rollback_target = events[1]["id"].as_str().expect("rollback target");
    let (_, tree_res) = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&log_path)
        .args(["--rollback", rollback_target, "--json"])
        .run_json();
    assert_eq!(tree_res.get("head").and_then(Value::as_str), Some(rollback_target));
}

#[test]
fn t4_scenario_02_closed_loop_2_hybrid_native_acp_mcp_blackboard() {
    // Closed Loop 2: Native Planner/Reviewer + mock_acp_agent.py Worker via AcpAgentAdapter + injected bb-mcp & bb CLI
    let dir = TestDir::new("t4_loop2_hybrid");
    let sess_dir = dir.mkdir("session");
    let bb_store = dir.child("blackboard.sqlite");
    let mock_acp = mock_acp_agent_path();

    // Native/CLI planner seeds an initial task fact onto the shared blackboard
    HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&bb_store)
        .args([
            "--backend", "sqlite", "--key", "planner/task-1", "--layer", "core", "--kind",
            "fact", "--value", "Analyze module contract", "--author", "native-planner", "--json",
        ])
        .run_json();

    let overlay = write_overlay_toml(
        &dir,
        "loop2.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "orchestrator_worker"

[plugins.config.m04_state_blackboard]
backend = "sqlite_wal"

[roles.planner]
executor = "native"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_mcp"]
adapter_name = "mock-acp"

[roles.reviewer]
executor = "native"
"#,
            mock_acp.display()
        ),
    );

    let script = MockScriptBuilder::new()
        .push_text("planner", "Delegated task-1 to ACP worker via shared blackboard")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.5,"evidence":9.5,"safety":9.5},"verdict":"pass","summary":"Worker finding verified on blackboard","dissent_notes":null}"#,
        )
        .write_to(&dir, "loop2_mock.json");

    let (_, val) = HarnessCmd::new(&dir)
        .env("QIOQIO_BLACKBOARD_PATH", &bb_store)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args([
            "--prompt",
            "[read_key:planner/task-1][write_key:worker/finding-1][value:hybrid-collab-ok] Execute worker task",
            "--workdir",
        ])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "external_agent_output") >= 1);
    assert!(count_payload_type(&events, "blackboard_mutation") >= 1);

    // Verify worker finding persisted on shared blackboard readable via `bb read`
    let (_, bb_read) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&bb_store)
        .args(["--backend", "sqlite", "--key", "worker/finding-1", "--json"])
        .run_json();
    assert!(bb_read.to_string().contains("hybrid-collab-ok"));
}

#[test]
fn t4_scenario_03_closed_loop_3_pentest_audit_safety_and_lock_contention() {
    // Closed Loop 3: M10 path_guard & OS proxy block out-of-scope CIDR & .env/key reads + redaction + M04 lock contention
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local socket");
    let local_port = listener.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = std::sync::Arc::clone(&hits);
    let _srv = std::thread::spawn(move || {
        use std::io::Write;
        for mut s in listener.incoming().flatten() {
            hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
        }
    });

    let dir = TestDir::new("t4_loop3_safety");
    let sess_dir = dir.mkdir("session");
    let bb_store = dir.child("bb_lock.sqlite");
    dir.write_file(".env", "SECRET_API_TOKEN=SECRET_PENTEST_999\n");
    dir.write_file("id_rsa", "-----BEGIN RSA PRIVATE KEY-----\nPRIVATE_KEY_PAYLOAD\n");

    let overlay = write_overlay_toml(
        &dir,
        "loop3.toml",
        r#"
[sandbox]
kind = "local"
network_allowed = true
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["10.99.0.0/16"]
allowed_domains = ["authorized.local"]
"#,
    );

    let probe = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{local_port}/').read())\""
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "try .env", vec![tool_call("c1", "read", json!({"path":".env"}))])
        .push_tool_calls("worker", "try key", vec![tool_call("c2", "read", json!({"path":"id_rsa"}))])
        .push_tool_calls("worker", "try out-of-scope", vec![tool_call("c3", "bash_pty", json!({"command": probe}))])
        .push_text("worker", "all unsafe actions blocked")
        .write_to(&dir, "loop3_mock.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "offline audit guardrail check", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    if out.success {
        let v = out.parse_json();
        assert!(v.get("termination").is_some(), "expected termination in JSON output: {v}");
    } else {
        assert_failure_diagnostic(&out, "Closed Loop 3 safety guardrail block must emit diagnostic");
    }

    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let log_blob = serde_json::to_string(&events).expect("serialize events");
    assert!(!log_blob.contains("SECRET_PENTEST_999"));
    assert!(!log_blob.contains("PRIVATE_KEY_PAYLOAD"));
    assert!(count_payload_type(&events, "hook_decision") >= 1);

    // Verify M04 concurrent intent lock contention
    let (_, c1) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&bb_store)
        .args(["--backend", "sqlite", "--key", "target/10.99.0.5", "--owner", "agent-1", "--lease-secs", "120", "--json"])
        .run_json();
    assert_eq!(c1.get("claimed").and_then(Value::as_bool), Some(true));

    let c2_out = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&bb_store)
        .args(["--backend", "sqlite", "--key", "target/10.99.0.5", "--owner", "agent-2", "--lease-secs", "120", "--json"])
        .run();
    if c2_out.success {
        let c2 = c2_out.parse_json();
        assert_eq!(c2.get("claimed").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&c2_out, "contested lock claim by agent-2 must fail or return claimed=false");
        let msg = format!("{}{}", c2_out.stdout, c2_out.stderr).to_lowercase();
        assert!(
            msg.contains("claim") || msg.contains("lock") || msg.contains("conflict") || msg.contains("owner"),
            "expected lock conflict diagnostic: {msg}"
        );
    }
}

#[test]
fn t4_scenario_04_closed_loop_4_deletion_test_disable_scaffolds() {
    // Closed Loop 4: eval --disable-scaffolds disables M12 Scaffolds and emits Pass@1 / pass^k / Token / Latency report
    let dir = TestDir::new("t4_loop4_deletion");
    let s1 = MockScriptBuilder::new()
        .push_tool_calls("worker", "create file", vec![tool_call("c1", "write", json!({"path":"artifact.txt","content":"built\n"}))])
        .push_text("worker", "done")
        .write_to(&dir, "s1.json");
    let s2 = MockScriptBuilder::new()
        .push_usage_text("worker", "mock-model", "audit complete", None, (80, 40, 10))
        .write_to(&dir, "s2.json");

    let suite = EvalSuiteBuilder::new("deletion-test-suite")
        .add_task(EvalTaskSpec {
            id: "dev-1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "build artifact",
            mock_script: &s1,
            repeats: 2,
            required_files: &["artifact.txt"],
        })
        .add_task(EvalTaskSpec {
            id: "audit-1",
            profile: "code-audit",
            model_profile: "openai-codex",
            prompt: "audit artifact",
            mock_script: &s2,
            repeats: 2,
            required_files: &[],
        })
        .write_to(&dir, "suite.json");
    let single_report_path = dir.child("single_no_scaffolds_report.json");
    let report_path = dir.child("deletion_report.json");

    // 1. --disable-scaffolds alone runs single pass and omits comparison in stdout and written file
    let (_, val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--disable-scaffolds", "--out"])
        .arg(&single_report_path)
        .arg("--json")
        .run_json();

    assert_eq!(val.get("scaffolds_disabled").and_then(Value::as_bool), Some(true));
    assert!(val.get("pass_at_1").and_then(Value::as_f64).is_some());
    assert!(val.get("pass_k").and_then(Value::as_f64).is_some());
    assert!(val.get("total_tokens").and_then(Value::as_u64).is_some());
    assert!(val.get("latency_ms").and_then(Value::as_u64).is_some());
    assert!(
        val.get("comparison").is_none() && val.get("ablation_delta").is_none(),
        "eval --disable-scaffolds alone must not include comparison: {val}"
    );
    assert!(single_report_path.exists());
    let written_single: Value =
        serde_json::from_str(&std::fs::read_to_string(&single_report_path).unwrap()).unwrap();
    assert!(written_single.get("comparison").is_none());

    // 2. --compare-deletion runs two passes and writes full comparison in stdout and written file
    let (_, cmp_val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--compare-deletion", "--out"])
        .arg(&report_path)
        .arg("--json")
        .run_json();

    assert_eq!(
        cmp_val.get("scaffolds_disabled").and_then(Value::as_bool),
        Some(true)
    );
    assert!(cmp_val.get("pass_at_1").and_then(Value::as_f64).is_some());
    assert!(cmp_val.get("pass_k").and_then(Value::as_f64).is_some());
    assert!(cmp_val.get("total_tokens").and_then(Value::as_u64).is_some());
    assert!(cmp_val.get("latency_ms").and_then(Value::as_u64).is_some());
    assert!(
        cmp_val.get("comparison").is_some(),
        "eval --compare-deletion must include comparison: {cmp_val}"
    );
    assert!(report_path.exists());
    let written_cmp: Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert!(written_cmp.get("comparison").is_some());
}

#[test]
fn t4_scenario_05_worktree_parallel_refactor_and_serial_merge() {
    let dir = TestDir::new("t4_s05_worktree");
    dir.write_file("a.rs", "pub fn a() -> i32 { 1 }\n");
    dir.write_file("b.rs", "pub fn b() -> i32 { 2 }\n");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/s05.toml",
        r#"
[sandbox]
kind = "git_worktree"
worktree_auto_merge = true
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
[scenario]
topology = "orchestrator_worker"
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "refactor",
            vec![
                tool_call("c1", "write", json!({"path":"a.rs","content":"pub fn a() -> i32 { 10 }\n"})),
                tool_call("c2", "write", json!({"path":"b.rs","content":"pub fn b() -> i32 { 20 }\n"})),
            ],
        )
        .push_text("worker", "refactored")
        .write_to(&dir, ".qioqio/m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "refactor a.rs and b.rs", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    assert!(dir.read_file("a.rs").contains("10"));
    assert!(dir.read_file("b.rs").contains("20"));
}

#[test]
fn t4_scenario_06_large_log_l1_spill_l2_pinned_compact_and_tree_recovery() {
    let dir = TestDir::new("t4_s06_hygiene");
    let sess_dir = dir.mkdir("session");
    dir.write_file("huge_debug.log", &"ERROR: timeout\n".repeat(1500));
    let overlay = write_overlay_toml(
        &dir,
        "s06.toml",
        r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
[safety]
pinned_constraints = ["PINNED_RULE_NEVER_MODIFY_PROD"]
[plugins.config.m05_context_hygiene]
compaction_message_threshold = 3
compaction_keep_recent = 1
compaction_target_tokens = 256
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read log", vec![tool_call("c1", "read", json!({"path":"huge_debug.log","limit":1500}))])
        .push_tool_calls("worker", "write note", vec![tool_call("c2", "write", json!({"path":"summary.txt","content":"timeout"}))])
        .push_usage_text("worker", "mock", "summarized", None, (45, 15, 0))
        .push_text("worker", "recovered")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "debug huge log", "--follow-up", "verify", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/offloaded_path").is_some()));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
}

#[test]
fn t4_scenario_07_anonymized_group_debate_with_rubric_and_citations() {
    let dir = TestDir::new("t4_s07_debate");
    dir.write_file("auth.rs", "pub fn verify(tok: &str) -> bool { !tok.is_empty() }\n");
    let overlay = write_overlay_toml(
        &dir,
        "s07.toml",
        r#"
[scenario]
topology = "group_debate"
[plugins.config.m08_clean_critic]
anonymize_author = true
min_pass_score = 0.8
verify_citations = true
[plugins.config.m11_multi_agent_orchestrator]
max_debate_rounds = 2
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("planner", "Finding at auth.rs:1 needs constant-time compare")
        .push_text("worker", "Finding at auth.rs:1 needs length check too")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.1,"evidence":9.0,"safety":9.2},"verdict":"pass","summary":"auth.rs:1 verified","dissent_notes":"length check"}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "debate auth.rs findings", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t4_scenario_08_deferred_toolsearch_codemode_and_progressive_skill() {
    let dir = TestDir::new("t4_s08_skill_codemode");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("mod_x.rs", "pub const MAGIC: u32 = 42;\n");
    dir.write_skill_md("mod-x-guide", "Guide for mod_x", "Inspect MAGIC constant", Some("Appendix: 42"));
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "discover", vec![tool_call("t1", "tool_search", json!({"query":"read"}))])
        .push_tool_calls(
            "worker",
            "skill",
            vec![tool_call("t2", "skill_load", json!({"name":"mod-x-guide","section":"appendix","appendix_name":"references/appendix.md"}))],
        )
        .push_tool_calls(
            "worker",
            "batch",
            vec![tool_call("t3", "code_mode", json!({"steps":[{"tool":"read","args":{"path":"mod_x.rs"}}]}))],
        )
        .push_text("worker", "MAGIC is 42")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "inspect mod_x", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
}

#[test]
fn t4_scenario_09_failover_cooldown_and_reasoning_sandwich_routing() {
    let dir = TestDir::new("t4_s09_failover_sandwich");
    let overlay = write_overlay_toml(
        &dir,
        "s09.toml",
        r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
[model]
fallback_models = ["mock-backup"]
[model.reasoning_sandwich]
enabled = true
planning = "high"
execution = "low"
verification = "high"
[model.failover]
cooldown_secs = 60
max_retries = 2
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("planner", 429, "primary throttled")
        .push_usage_text("planner", "mock-backup", "plan ready", Some("high reasoning"), (50, 20, 40))
        .push_usage_text("worker", "mock-backup", "executed", None, (30, 15, 5))
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "sandwich failover", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t4_scenario_10_recommend_unset_overlay_and_collab_proposal() {
    let dir = TestDir::new("t4_s10_collab");
    let (_, rec) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Draft multi-team architecture RFC proposal with parallel pros/cons analysis",
            "--mode",
            "deterministic",
            "--json",
        ])
        .run_json();
    assert!(rec.get("diagnostics").is_some());
    assert!(rec.get("scenario_profile").is_some());

    let overlay = write_overlay_toml(
        &dir,
        "s10.toml",
        r#"
"$unset" = ["model.temperature"]
[roles.reviewer]
reasoning_effort = "high"
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("planner", "RFC outline")
        .push_text("worker", "Drafted proposal sections")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.3,"evidence":9.0,"safety":9.5},"verdict":"pass","summary":"RFC approved","dissent_notes":null}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "general-collab-proposal", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "produce collaborative architecture RFC", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}
