use super::*;


// ============================================================================
// F17: `/distill` (`ACE-Lite`) Skill Evolution (5 tests)
// ============================================================================

#[test]
fn t1_f17_01_verified_recovery_after_tool_error_shows_non_intrusive_toast() {
    let dir = TestDir::new("ux_t1_f17_01");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "try bad read",
            vec![tool_call("c1", "read", json!({"path": "missing_file.txt"}))],
        )
        .push_tool_calls(
            "worker",
            "write and verify",
            vec![tool_call("c2", "write", json!({"path": "fixed.txt", "content": "ok\n"}))],
        )
        .push_text("worker", "recovered and verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock).run_with_stdin(b"fix it\n/quit\n");
    assert!(out.success, "recovery run failed: {}", out.stderr);
    assert!(
        out.stdout.contains("/distill"),
        "expected non-intrusive /distill hint after verified recovery:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f17_02_distill_offline_generates_four_section_skill_md_preview() {
    let dir = TestDir::new("ux_t1_f17_02");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "read", json!({"path": "nonexistent.rs"}))],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c2", "write", json!({"path": "ok.rs", "content": "fn ok() {}\n"}))],
        )
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"fix build\n/distill fix-cargo-lock\ny\n/quit\n");
    assert!(out.success, "/distill failed: {}", out.stderr);

    let skill_path = dir.child(".agents/skills/fix-cargo-lock/SKILL.md");
    assert!(skill_path.exists(), "expected distilled SKILL.md at {}", skill_path.display());
    let content = fs::read_to_string(&skill_path).unwrap();
    for section in ["When to Use", "Procedure", "Pitfalls", "Verification"] {
        assert!(content.contains(section), "SKILL.md missing '{section}':\n{content}");
    }
}

#[test]
fn t1_f17_03_distill_confirm_writes_skill_md_and_refreshes_m02_index() {
    let dir = TestDir::new("ux_t1_f17_03");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c1", "read", json!({"path": "absent.txt"}))],
        )
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call("c2", "write", json!({"path": "fixed.txt", "content": "done\n"}))],
        )
        .push_text("worker", "verified")
        .push_text("worker", "used refreshed skill")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"fix issue\n/distill my-recovery-skill\ny\nnext turn\n/quit\n");
    assert!(out.success, "/distill + M02 refresh failed: {}", out.stderr);
    assert!(dir.exists(".agents/skills/my-recovery-skill/SKILL.md"));

    // Confirm M02 skill_load or skill index picked up my-recovery-skill in the same session
    let events_raw = fs::read_to_string(sess.join("events.jsonl")).unwrap();
    assert!(
        events_raw.contains("my-recovery-skill") || out.stdout.contains("my-recovery-skill"),
        "expected M02 index refresh to surface my-recovery-skill"
    );
}

#[test]
fn t1_f17_04_distill_default_skill_name_when_omitted() {
    let dir = TestDir::new("ux_t1_f17_04");
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "read", json!({"path": "nope.txt"}))])
        .push_tool_calls("worker", "", vec![tool_call("c2", "write", json!({"path": "ok.txt", "content": "1\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = chat_plain_local(&dir, &sess, &mock)
        .run_with_stdin(b"recover\n/distill\ny\n/quit\n");
    assert!(out.success, "/distill without name failed: {}", out.stderr);
    let skills_dir = dir.child(".agents/skills");
    assert!(skills_dir.exists());
    let count = fs::read_dir(&skills_dir).unwrap().count();
    assert!(count >= 1, "expected auto-named skill dir under .agents/skills");
}

#[test]
fn t1_f17_05_distill_writes_only_from_host_controller_outside_child_sandbox() {
    let dir = TestDir::new("ux_t1_f17_05");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        "readonly_audit.toml",
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n",
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls("worker", "", vec![tool_call("c1", "read", json!({"path": "no.txt"}))])
        .push_tool_calls("worker", "", vec![tool_call("c2", "write", json!({"path": "yes.txt", "content": "ok\n"}))])
        .push_text("worker", "verified")
        .write_to(&dir, "mock.json");

    let sess = dir.child("sess");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"run\n/distill host-written-skill\ny\n/quit\n");
    assert!(out.success);
    assert!(dir.exists(".agents/skills/host-written-skill/SKILL.md"));
}

// ============================================================================
// F18: Offline Tests, Redaction & Docs Sync (2 tests)
// ============================================================================

#[test]
fn t1_f18_01_required_docs_synced_and_docs_agents_md_under_100_lines() {
    let root = workspace_root();
    for rel in [
        "README.md",
        "docs/CONFIG_AND_PROFILES.md",
        "docs/PROTOCOLS_AND_SCHEMAS.md",
        "docs/SECURITY_AND_SANDBOX.md",
        "docs/EXTENDING.md",
        "docs/AGENTS.md",
    ] {
        let path = root.join(rel);
        assert!(path.exists(), "missing required doc '{}'", path.display());
    }
    let agents_lines = fs::read_to_string(root.join("docs/AGENTS.md"))
        .expect("read docs/AGENTS.md")
        .lines()
        .count();
    assert!(
        agents_lines <= 100,
        "docs/AGENTS.md must stay <= 100 lines, got {agents_lines}"
    );
}

#[test]
fn t1_f18_02_test_dir_cleanup_and_offline_isolation_smoke() {
    let dir_path;
    {
        let dir = TestDir::new("ux_t1_f18_02");
        dir_path = dir.path().to_path_buf();
        assert!(dir.qioqio_home().ends_with(".qioqio"));
        let out = HarnessCmd::new(&dir).arg("--version").run();
        assert!(out.success);
    }
    assert!(
        !dir_path.exists(),
        "TestDir Drop must remove temp dir '{}'",
        dir_path.display()
    );
}
