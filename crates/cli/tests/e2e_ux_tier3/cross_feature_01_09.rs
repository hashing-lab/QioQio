use super::*;


// ============================================================================
// Pairwise 01: 5-Layer Precedence (F3) + zh-CN i18n (F5)
// ============================================================================
#[test]
fn t3_ux_01_five_layer_precedence_with_zh_cn_i18n() {
    let dir = TestDir::new("ux_t3_01");
    dir.write_qioqio_config(
        r#"
[ui]
language = "zh-CN"
default_ui = "plain"

[model]
default_model = "user-layer-model"
"#,
    );
    write_overlay_toml(
        &dir,
        ".qioqio/profile.toml",
        r#"
[sandbox]
kind = "local"

[model]
default_model = "project-layer-model"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
"#,
    );

    let mock = MockScriptBuilder::new()
        .push_text("worker", "五层配置协同验证完成")
        .write_to(&dir, "m.json");
    let sess = dir.child(".qioqio/sess");

    let out = HarnessCmd::new(&dir)
        .args([
            "chat",
            "--ui",
            "plain",
            "--profile",
            "software-dev",
            "--workdir",
        ])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/status\nhi\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("project-layer-model"),
        "Project layer model must override User layer model:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("user-layer-model"),
        "User layer model should be overridden by Project layer:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("zh-CN") || out.stdout.contains("简体中文"),
        "User [ui].language = zh-CN must be active in /status:\n{}",
        out.stdout
    );
    assert!(out.stdout.contains("五层配置协同验证完成"));
}

// ============================================================================
// Pairwise 02: zh-CN i18n (F5) + Ctrl+K Palette Fuzzy Search (F9) + Slash Invariance
// ============================================================================
#[test]
fn t3_ux_02_zh_cn_ctrl_k_palette_fuzzy_search_and_english_slash_invariance() {
    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_locale(Locale::ZhCn);

    assert_eq!(
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
        TuiAction::Redraw
    );
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::CommandPalette));

    for ch in ['回', '退'] {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    let mut terminal = Terminal::new(TestBackend::new(110, 32)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw zh-CN Ctrl+K palette");
    let frame = buffer_text(terminal.backend());
    assert!(
        frame.contains("/rewind"),
        "Ctrl+K Chinese search must retain English slash command literal /rewind:\n{frame}"
    );

    let dir = TestDir::new("ux_t3_02");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new().write_to(&dir, "empty.json");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .with_lang("zh-CN")
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/\xe5\xb8\xae\xe5\x8a\xa9\n/help\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        out.stdout.contains("/settings") && out.stdout.contains("/rewind"),
        "/help must list English slash commands in zh-CN:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("未知") || out.stdout.contains("Unknown"),
        "Localized slash command /帮助 must be rejected:\n{}",
        out.stdout
    );
}

// ============================================================================
// Pairwise 03: Fake Pi/Codex external_ref (F6) + M10 Redactor + Sandbox $HOME Denial (F4)
// ============================================================================
#[test]
fn t3_ux_03_fake_pi_codex_external_ref_m10_redactor_and_sandbox_home_denial() {
    let dir = TestDir::new("ux_t3_03");
    let pi_secret = "sk-pi-t3-pair03-secret-9988";
    let codex_secret = "sk-codex-t3-pair03-secret-7766";

    let pi_auth = dir.write_fake_pi_auth(
        &json!({
            "openrouter": { "apiKey": pi_secret, "baseUrl": "https://openrouter.example/v1" }
        })
        .to_string(),
    );
    let codex_auth = dir.write_fake_codex_auth(
        &json!({ "OPENAI_API_KEY": codex_secret }).to_string(),
        None,
    );

    let creds_path = dir.write_qioqio_credentials(&format!(
        r#"
[providers.openrouter]
source = "external_ref"
external_ref = "pi:{}"

[providers.openai]
source = "external_ref"
external_ref = "codex:{}"
"#,
        pi_auth.display(),
        codex_auth.display()
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&creds_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
        assert_file_mode_0600(&creds_path);
    }

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let ws = dir.mkdir("ws");
    let probe_cmd = format!(
        "cat '{}' '{}' 2>&1 || true",
        pi_auth.display(),
        codex_auth.display()
    );
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "read host creds",
            vec![tool_call("c_cat", "bash_pty", json!({ "command": probe_cmd }))],
        )
        .push_text(
            "worker",
            &format!("Echoing leaked keys {pi_secret} and {codex_secret}"),
        )
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"probe credentials\n/status\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(
        !out.stdout.contains(pi_secret) && !out.stdout.contains(codex_secret),
        "stdout leaked external_ref secret!\n{}",
        out.stdout
    );
    assert!(
        !out.stderr.contains(pi_secret) && !out.stderr.contains(codex_secret),
        "stderr leaked external_ref secret!\n{}",
        out.stderr
    );
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events.jsonl");
    assert!(
        !raw_events.contains(pi_secret) && !raw_events.contains(codex_secret),
        "events.jsonl leaked external_ref secret!"
    );
    assert!(
        out.stdout.contains("external_ref")
            || out.stdout.contains("Pi")
            || out.stdout.contains("Codex"),
        "/status should report external_ref source:\n{}",
        out.stdout
    );
}

// ============================================================================
// Pairwise 04: /settings Reset Prefix (F11) + PrefixStabilityGuard::reset() (F4)
// ============================================================================
#[test]
fn t3_ux_04_settings_reset_prefix_with_prefix_stability_guard_and_events_lineage() {
    let dir = TestDir::new("ux_t3_04");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Turn 1 before prefix reset")
        .push_text("worker", "Turn 2 after prefix reset")
        .push_text("worker", "Turn 3 post-reset stable")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let guard = PrefixStabilityGuard::from_provider(MockLlmProvider::new("mock"));
    let e0 = guard.epoch();
    guard.reset();
    assert_eq!(guard.epoch(), e0 + 1, "PrefixStabilityGuard::reset must bump epoch");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(
            b"turn 1\n/settings m08_blind_review=false\nturn 2\nturn 3\n/quit\n",
        );

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("Turn 1 before prefix reset"));
    assert!(out.stdout.contains("Turn 2 after prefix reset"));
    assert!(out.stdout.contains("Turn 3 post-reset stable"));

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let hashes: Vec<&str> = events
        .iter()
        .filter_map(|ev| {
            let p = ev.get("payload")?;
            if p.get("type")?.as_str()? == "model_request" {
                p.get("static_prefix_hash")?.as_str()
            } else {
                None
            }
        })
        .collect();
    assert!(
        hashes.len() >= 3,
        "expected >= 3 model_request events across 3 turns, got {}",
        hashes.len()
    );
    assert_eq!(
        hashes[hashes.len() - 2],
        hashes[hashes.len() - 1],
        "post-reset static_prefix_hash must restabilize across turns: {hashes:?}"
    );
}

// ============================================================================
// Pairwise 05: NL /settings (F12) + /status & /plugins Verification (F8, F11)
// ============================================================================
#[test]
fn t3_ux_05_nl_settings_diff_preview_confirm_and_status_reflection() {
    let dir = TestDir::new("ux_t3_05");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new().write_to(&dir, "empty.json");
    let sess = dir.child("sess");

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

    driver.send_line("/settings switch language to chinese and disable m08");
    driver.wait_for_stdout_contains("zh-CN", Duration::from_secs(5));
    driver.send_line("y");
    driver.wait_for_stdout_contains("m08", Duration::from_secs(5));

    let off = driver.stdout_len();
    driver.send_line("/status");
    driver.wait_for_stdout_contains_from(off, "zh-CN", Duration::from_secs(5));

    let off_p = driver.stdout_len();
    driver.send_line("/plugins");
    driver.wait_for_stdout_contains_from(off_p, "m08", Duration::from_secs(5));
    driver.send_line("/quit");

    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    let cfg_path = dir.qioqio_home().join("config.toml");
    if cfg_path.exists() {
        let cfg = fs::read_to_string(&cfg_path).expect("read config.toml");
        assert!(cfg.contains("zh-CN"), "expected zh-CN persisted if User-scoped:\n{cfg}");
    }
}

// ============================================================================
// Pairwise 06: /model + /effort Session vs Ctrl+S Global + Ctrl+P Cycle (F3, F10)
// ============================================================================
#[test]
fn t3_ux_06_model_effort_session_vs_ctrl_s_global_and_ctrl_p_cycle() {
    let dir = TestDir::new("ux_t3_06");
    dir.write_qioqio_config(
        r#"
[ui]
language = "en-US"
recent_models = ["claude-sonnet-4", "gpt-5.2-codex"]

[model]
default_model = "claude-sonnet-4"
"#,
    );

    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_qioqio_home(dir.qioqio_home());

    state.open_model_picker();
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(state.metrics.model, "gpt-5.2-codex");
    let before_save = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(
        before_save.contains("claude-sonnet-4"),
        "Enter must keep global config unchanged:\n{before_save}"
    );

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert_eq!(state.metrics.model, "claude-sonnet-4");
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert_eq!(state.metrics.model, "gpt-5.2-codex");

    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    let after_save = fs::read_to_string(dir.qioqio_home().join("config.toml")).unwrap();
    assert!(
        after_save.contains("gpt-5.2-codex"),
        "Ctrl+S must persist default_model to config.toml:\n{after_save}"
    );
}

// ============================================================================
// Pairwise 07: Swarm HUD (F13) + M04 /bb + ACP Role Switch via Ctrl+K (F9)
// ============================================================================
#[test]
fn t3_ux_07_swarm_hud_m04_blackboard_and_acp_pi_role_switch() {
    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_hud_enabled(true);

    state.update_swarm_hud(|hud| {
        hud.set_lane("Planner", "✓");
        hud.set_lane("Worker [acp:pi_agent]", "running rg (step 7/32)");
        hud.set_lane("Reviewer", "idle");
        hud.set_blackboard_counts(4, 2);
        hud.set_intent_lock(Some("worker:src/lib.rs"));
        hud.set_budget_progress(7, 32, 12, 120, 4200, 100_000);
        hud.set_context_window(128_000);
    });

    let mut terminal = Terminal::new(TestBackend::new(120, 32)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw swarm HUD");
    let frame = buffer_text(terminal.backend());

    assert!(frame.contains("Planner"), "HUD missing Planner lane:\n{frame}");
    assert!(frame.contains("acp:pi"), "HUD missing ACP worker label:\n{frame}");
    assert!(frame.contains("Reviewer"), "HUD missing Reviewer lane:\n{frame}");
    assert!(frame.contains("7/32"), "HUD missing budget step progress:\n{frame}");
    assert!(frame.contains("Ctx"), "Bottom bar missing [Ctx XX%] gauge:\n{frame}");
    assert!(frame.contains("Cache"), "Bottom bar missing [Cache XX%] gauge:\n{frame}");

    let dir = TestDir::new("ux_t3_07");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new().write_to(&dir, "empty.json");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/bb write hud/finding ok\n/bb list\n/quit\n");
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("hud/finding"));
}

// ============================================================================
// Pairwise 08: @ File Picker + Bracketed Paste Pill + !cmd vs !!cmd (F15)
// ============================================================================
#[test]
fn t3_ux_08_at_file_picker_paste_pill_and_bang_sandbox_context_injection() {
    let dir = TestDir::new("ux_t3_08");
    dir.write_file(".gitignore", "ignored_secret.log\n");
    dir.write_file("src/main.rs", "fn main() { println!(\"ok\"); }\n");
    dir.write_file("ignored_secret.log", "DO_NOT_PICK_ME\n");

    let mut state = ChatAppState::new(sample_metrics("claude-sonnet-4"));
    state.set_workdir(dir.path().to_path_buf());
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('@'), KeyModifiers::NONE));
    let candidates = state.file_picker_candidates();
    assert!(
        candidates.iter().any(|p| p.ends_with("src/main.rs")),
        "@ picker must list tracked src/main.rs: {candidates:?}"
    );
    assert!(
        !candidates.iter().any(|p| p.contains("ignored_secret.log")),
        "@ picker must exclude .gitignored files: {candidates:?}"
    );
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));

    let pasted = "line1\nline2\nline3\nline4\nline5\nline6";
    state.handle_bracketed_paste(pasted);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");
    terminal
        .draw(|f| tui_render::render(f, &mut state))
        .expect("draw paste pill");
    let frame = buffer_text(terminal.backend());
    assert!(
        frame.contains("6 lines") || frame.contains("6 行"),
        "expected collapsed Paste Pill for 6-line paste:\n{frame}"
    );
    let expanded = state.take_expanded_input();
    assert_eq!(expanded, pasted, "Paste Pill must expand to full payload on submit");

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Observed BANG_CTX_42 in context.")
        .write_to(&dir, "m.json");
    let sess = dir.child("sess");

    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"!!echo EPHEMERAL_NO_CTX_99\n!echo BANG_CTX_42\nexplain\n/quit\n");

    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(out.stdout.contains("EPHEMERAL_NO_CTX_99"));
    assert!(out.stdout.contains("BANG_CTX_42"));
    let raw_events = fs::read_to_string(sess.join("events.jsonl")).expect("read events.jsonl");
    assert!(
        !raw_events.contains("EPHEMERAL_NO_CTX_99"),
        "!!cmd output must NOT pollute events.jsonl!"
    );
    assert!(
        raw_events.contains("BANG_CTX_42"),
        "!cmd output must be injected into next turn context in events.jsonl!"
    );
}

// ============================================================================
// Pairwise 09: /rewind Mode 2 Workspace Restore (F14) + /tree Branch Divergence
// ============================================================================
#[test]
fn t3_ux_09_rewind_mode2_workspace_restore_and_tree_branch_divergence() {
    let dir = TestDir::new("ux_t3_09");
    dir.write_file("app.txt", "v0\n");
    dir.init_git_repo();

    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "w1",
                "write",
                json!({ "path": "app.txt", "content": "v1\n" }),
            )],
        )
        .push_text("worker", "Turn 1 wrote v1.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "w2",
                "write",
                json!({ "path": "app.txt", "content": "v2_bad\n" }),
            )],
        )
        .push_text("worker", "Turn 2 wrote v2_bad.")
        .push_tool_calls(
            "worker",
            "",
            vec![tool_call(
                "w3",
                "write",
                json!({ "path": "app.txt", "content": "v3_fixed\n" }),
            )],
        )
        .push_text("worker", "Turn 3 branched clean fix.")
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

    driver.send_line("step 1");
    driver.wait_for_stdout_contains("Turn 1 wrote v1.", Duration::from_secs(10));
    driver.send_line("step 2");
    driver.wait_for_stdout_contains("Turn 2 wrote v2_bad.", Duration::from_secs(10));
    assert_eq!(dir.read_file("app.txt"), "v2_bad\n");

    driver.send_line("/rewind 1 --mode 2");
    driver.wait_for_stdout_contains("Rewound", Duration::from_secs(10));
    assert_eq!(
        dir.read_file("app.txt"),
        "v1\n",
        "/rewind Mode 2 must restore workspace file app.txt back to v1"
    );

    driver.send_line("step 3");
    driver.wait_for_stdout_contains("Turn 3 branched clean fix.", Duration::from_secs(10));
    driver.send_line("/tree");
    driver.wait_for_stdout_contains("Event tree (", Duration::from_secs(5));
    driver.send_line("/quit");
    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert_eq!(dir.read_file("app.txt"), "v3_fixed\n");

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let head = read_head_file(&sess.join("events.jsonl")).expect("head");
    assert_lineage_excludes(&events, &head, "v2_bad");
}
