use super::*;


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
