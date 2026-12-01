use super::*;


// ============================================================================
// Scenario 1: Zero-Friction First-Run Setup (zh-CN) + Pi Import (0600) + /doctor
// ============================================================================
#[test]
fn t4_ux_s01_zero_friction_setup_zh_cn_pi_import_0600_and_doctor() {
    let dir = TestDir::new("ux_t4_s01");
    let pi_secret = "sk-pi-scenario1-9f2a";
    dir.write_fake_pi_auth(
        &json!({
            "openrouter": {
                "apiKey": pi_secret,
                "baseUrl": "https://openrouter.example/v1"
            }
        })
        .to_string(),
    );
    dir.write_fake_codex_auth(
        &json!({ "auth_mode": "chatgpt_oauth", "tokens": { "access_token": "oauth-tok-s01" } })
            .to_string(),
        None,
    );
    let bin_dir = dir
        .write_fake_bin("codex-acp", "#!/bin/sh\nexit 0\n")
        .parent()
        .unwrap()
        .to_path_buf();

    // 5-step zero-friction setup: Step 1 select zh-CN -> <= 3 Enters to import highlighted Pi cred & finish
    let setup_out = HarnessCmd::new(&dir)
        .prepend_path(&bin_dir)
        .args(["setup", "--ui", "plain"])
        .run_with_stdin(b"zh\nimport\n\n\n");

    assert!(setup_out.success, "setup failed: {}", setup_out.stderr);
    assert!(
        !setup_out.stdout.contains(pi_secret),
        "setup output must mask scanned Pi secret:\n{}",
        setup_out.stdout
    );
    assert!(
        setup_out.stdout.contains("9f2a"),
        "setup output should show masked tail 9f2a:\n{}",
        setup_out.stdout
    );

    let cfg_path = dir.qioqio_home().join("config.toml");
    let creds_path = dir.qioqio_home().join("credentials.toml");
    assert!(cfg_path.exists(), "config.toml must be persisted by setup");
    assert!(creds_path.exists(), "credentials.toml must be persisted on import");
    assert_file_mode_0600(&creds_path);

    let cfg_text = fs::read_to_string(&cfg_path).expect("read config.toml");
    assert!(cfg_text.contains("zh-CN"), "expected zh-CN persisted in config.toml:\n{cfg_text}");

    // Follow-up chat session inherits zh-CN, runs /doctor, and scrubs secret if LLM echoes it
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", &format!("不小心输出 {pi_secret}"))
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let chat_out = HarnessCmd::new(&dir)
        .prepend_path(&bin_dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/doctor\nhello\n/quit\n");

    assert!(chat_out.success, "chat failed: {}", chat_out.stderr);
    assert!(chat_out.stdout.contains("codex-acp"), "/doctor must list codex-acp");
    assert!(
        !chat_out.stdout.contains(pi_secret) && !chat_out.stderr.contains(pi_secret),
        "M10 Redactor must scrub imported Pi key from terminal output"
    );
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!raw_events.contains(pi_secret), "events.jsonl leaked imported Pi key");
}

// ============================================================================
// Scenario 2: Bilingual Ctrl+K Palette + NL /settings + Reset Prefix Chat
// ============================================================================
// ============================================================================
// Scenario 3: Multi-Role Swarm HUD + Narrow Collapse + Ctx/Cache Gauges
// ============================================================================
// ============================================================================
// Scenario 4: Full Coding Loop (@ Picker + Paste Pill + ! vs !! + Ctrl+O + Ctrl+Y)
// ============================================================================
// ============================================================================
// Scenario 5: /rewind Dual-Mode Time Machine (Mode 1 vs Mode 2 + Branching)
// ============================================================================
#[test]
fn t4_ux_s05_rewind_dual_mode_memory_only_vs_workspace_snapshot_branching() {
    let dir = TestDir::new("ux_t4_s05");
    dir.write_file("app.py", "VERSION = 0\n");
    dir.init_git_repo();

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_1",
                "write",
                json!({ "path": "app.py", "content": "VERSION = 1\n" }),
            )],
        )
        .push_text("worker", "Turn 1 committed VERSION = 1.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_2a",
                "write",
                json!({ "path": "app.py", "content": "VERSION = 2_MEM_KEEP\n" }),
            )],
        )
        .push_text("worker", "Turn 2a wrote VERSION = 2_MEM_KEEP.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_2b",
                "write",
                json!({ "path": "app.py", "content": "VERSION = 2_BAD_SNAPSHOT\n" }),
            )],
        )
        .push_text("worker", "Turn 2b wrote VERSION = 2_BAD_SNAPSHOT.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "s5_3",
                "write",
                json!({ "path": "app.py", "content": "VERSION = 3_FINAL\n" }),
            )],
        )
        .push_text("worker", "Turn 3 wrote VERSION = 3_FINAL.")
        .write_to(&dir, "m.json");
    let sess = dir.child(".qioqio/sess");

    let mut driver = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .spawn_piped(dir.path());

    driver.send_line("turn 1");
    driver.wait_for_stdout_contains("Turn 1 committed VERSION = 1.", Duration::from_secs(10));
    driver.send_line("turn 2a");
    driver.wait_for_stdout_contains("Turn 2a wrote VERSION = 2_MEM_KEEP.", Duration::from_secs(10));

    // Mode 1 (Memory Only): rolls back .head while preserving disk edit VERSION = 2_MEM_KEEP
    driver.send_line("/rewind 1 --mode 1");
    driver.wait_for_stdout_contains("Rewound", Duration::from_secs(10));
    assert_eq!(dir.read_file("app.py"), "VERSION = 2_MEM_KEEP\n");

    // Turn 2b creates bad workspace state, then Mode 2 restores workspace back to VERSION = 1
    driver.send_line("turn 2b");
    driver.wait_for_stdout_contains(
        "Turn 2b wrote VERSION = 2_BAD_SNAPSHOT.",
        Duration::from_secs(10),
    );
    assert_eq!(dir.read_file("app.py"), "VERSION = 2_BAD_SNAPSHOT\n");

    let off_rewind2 = driver.stdout_len();
    driver.send_line("/rewind 1 --mode 2");
    driver.wait_for_stdout_contains_from(off_rewind2, "Rewound", Duration::from_secs(10));
    assert_eq!(
        dir.read_file("app.py"),
        "VERSION = 1\n",
        "Mode 2 must restore workspace file state back to Turn 1"
    );

    driver.send_line("turn 3");
    driver.wait_for_stdout_contains("Turn 3 wrote VERSION = 3_FINAL.", Duration::from_secs(10));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_eq!(dir.read_file("app.py"), "VERSION = 3_FINAL\n");

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let head = read_head_file(&sess.join("events.jsonl")).expect("head");
    assert_lineage_excludes(&events, &head, "2_MEM_KEEP");
    assert_lineage_excludes(&events, &head, "2_BAD_SNAPSHOT");
    let active_lineage = walk_lineage(&events, &head);
    assert!(
        active_lineage.len() < events.len(),
        "rewound active lineage ({}) must be strictly shorter than raw append-only log ({})",
        active_lineage.len(),
        events.len()
    );
    let raw_blob = serde_json::to_string(&events).unwrap();
    assert!(
        raw_blob.contains("2_BAD_SNAPSHOT"),
        "events.jsonl must remain lossless append-only across /rewind"
    );
}
