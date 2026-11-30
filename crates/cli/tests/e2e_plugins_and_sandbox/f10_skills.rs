use super::*;


// ============================================================================
// F10: M02 Progressive Skills (SKILL.md / AGENTS.md) (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f10_skill_md_frontmatter_indexed_in_stage1() {
    let dir = TestDir::new("f10_index");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_skill_md("rust-audit", "Audit unsafe Rust blocks", "Full body instructions", None);
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "audit", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.exists(".agents/skills/rust-audit/SKILL.md"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let req = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("expected model_request event");
    assert!(
        req.pointer("/payload/message_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            >= 2,
        "expected M02 Stage-1 skill index system message injected alongside prompt: {req}"
    );
    assert_eq!(
        count_payload_type(&events, "tool_result"),
        0,
        "Stage 1 indexing must not eagerly invoke tools"
    );
}

#[test]
fn t1_f10_skill_body_loaded_on_demand_stage2() {
    let dir = TestDir::new("f10_body");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_skill_md(
        "ctf-rev",
        "Reverse engineering checklist",
        "STAGE2_BODY_MARKER: inspect ELF symbols",
        Some("STAGE3_APPENDIX_MARKER"),
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "load skill",
            vec![tool_call("s1", "skill_load", json!({"name":"ctf-rev","section":"body"}))],
        )
        .push_text("worker", "loaded")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "load skill", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.to_string().contains("STAGE2_BODY_MARKER")));
}

#[test]
fn t1_f10_skill_appendix_loaded_on_stage3() {
    let dir = TestDir::new("f10_appendix");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_skill_md(
        "sql-check",
        "SQL safety skill",
        "Stage 2 body",
        Some("STAGE3_APPENDIX_DETAILS"),
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "load appendix",
            vec![tool_call(
                "s1",
                "skill_load",
                json!({"name":"sql-check","section":"appendix","appendix_name":"references/appendix.md"}),
            )],
        )
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "appendix", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.to_string().contains("STAGE3_APPENDIX_DETAILS")));
}

#[test]
fn t1_f10_agents_md_map_injected_cleanly() {
    let dir = TestDir::new("f10_agents_md");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("AGENTS.md", "# Project Map\n- crates/core: kernel\n");
    let script = MockScriptBuilder::new().push_text("worker", "mapped").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "map", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f10_skill_index_does_not_mutate_static_prefix_hash() {
    let dir = TestDir::new("f10_prefix_ok");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_skill_md("s1", "Desc 1", "Body 1", None);
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "load", vec![tool_call("c1", "skill_load", json!({"name":"s1","section":"body"}))])
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "skill prefix", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    common::assert_prefix_hash_stable(&events);
}

#[test]
fn t2_f10_unknown_skill_request_returns_tool_error() {
    let dir = TestDir::new("f10_unknown");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "missing", vec![tool_call("c1", "skill_load", json!({"name":"no-such-skill"}))])
        .push_text("worker", "handled")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "missing skill", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))));
}

#[test]
fn t2_f10_malformed_skill_frontmatter_does_not_crash_session() {
    let dir = TestDir::new("f10_bad_yaml");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file(".agents/skills/broken/SKILL.md", "---\nname: [unclosed\n---\nbody\n");
    let script = MockScriptBuilder::new().push_text("worker", "survived").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad yaml", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f10_skill_name_traversal_blocked() {
    let dir = TestDir::new("f10_traversal");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "escape", vec![tool_call("c1", "skill_load", json!({"name":"../../etc/passwd"}))])
        .push_text("worker", "blocked")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "escape skill", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))));
}

#[test]
fn t2_f10_empty_skills_directory_handled_cleanly() {
    let dir = TestDir::new("f10_empty_skills");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.mkdir(".agents/skills");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "empty skills", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f10_oversized_agents_md_truncated_or_bounded_safely() {
    let dir = TestDir::new("f10_big_agents");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let big = "line\n".repeat(400);
    dir.write_file("AGENTS.md", &big);
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "big agents", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}
