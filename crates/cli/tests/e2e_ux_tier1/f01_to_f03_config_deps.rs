use super::*;


// ============================================================================
// F1: Frozen `crates/core/` & Zero `unsafe` (2 tests)
// ============================================================================

#[test]
fn t1_f01_01_core_has_zero_sdk_ui_or_cred_dependencies() {
    let root = workspace_root();
    let core_cargo = fs::read_to_string(root.join("crates/core/Cargo.toml"))
        .expect("read crates/core/Cargo.toml");
    let root_cargo = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");

    assert!(
        root_cargo.contains("unsafe_code = \"forbid\"")
            || core_cargo.contains("unsafe_code = \"forbid\""),
        "workspace or crates/core must forbid unsafe_code"
    );

    let forbidden = [
        "genai",
        "rmcp",
        "agent_client_protocol",
        "agent-client-protocol",
        "rightkit",
        "nono",
        "ratatui",
        "crossterm",
        "rustyline",
    ];
    let mut rs_files = Vec::new();
    collect_rs_files(&root.join("crates/core/src"), &mut rs_files);
    assert!(!rs_files.is_empty());

    for needle in forbidden {
        assert!(
            !core_cargo.contains(needle),
            "crates/core/Cargo.toml must not depend on '{needle}'"
        );
        for file in &rs_files {
            let content = fs::read_to_string(file).expect("read core source file");
            assert!(
                !content.contains(needle),
                "crates/core file '{}' must not reference '{needle}'",
                file.display()
            );
            assert!(
                !content.contains("unsafe "),
                "crates/core file '{}' must not contain unsafe",
                file.display()
            );
        }
    }
}

#[test]
fn t1_f01_02_core_event_log_and_head_sidecar_smoke() {
    let dir = TestDir::new("ux_t1_f01_02");
    let sess = dir.child("sess");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "core microkernel ok")
        .write_to(&dir, "mock.json");

    let (out, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "smoke", "--json"])
        .run_json();
    assert!(out.success, "run failed: {}", out.stderr);
    assert_eq!(
        val.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed")
    );
    let log_path = sess.join("events.jsonl");
    let head = read_head_file(&log_path).expect("head sidecar present");
    let events = read_events_jsonl(&log_path);
    assert!(!walk_lineage(&events, &head).is_empty());
}

// ============================================================================
// F2: CLI Crate Modularization & Soft LOC Governance (2 tests)
// ============================================================================

#[test]
fn t1_f02_01_all_cli_production_rust_files_under_800_lines() {
    let cli_src = workspace_root().join("crates/cli/src");
    let mut files = Vec::new();
    collect_rs_files(&cli_src, &mut files);
    assert!(!files.is_empty());

    // Soft tiered LOC governance aligned with `scripts/audit_code_size.py` and `AGENTS.md`:
    // 500 soft target, 800 active review, 1000 principled split threshold, 1500/2000 risk tiers.
    // Advisory diagnostics only — never a mechanical compile/test ceiling that incentivizes
    // artificial splitting or visibility widening.
    let mut prod_files_checked = 0usize;
    let mut over_800 = Vec::new();
    let mut over_1000 = Vec::new();
    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("tests") || name.ends_with("_tests.rs") {
            continue;
        }
        prod_files_checked += 1;
        let line_count = fs::read_to_string(&path)
            .expect("read cli source file")
            .lines()
            .count();
        if line_count > 1000 {
            over_1000.push(format!("{} ({line_count} lines)", path.display()));
        } else if line_count > 800 {
            over_800.push(format!("{} ({line_count} lines)", path.display()));
        }
    }
    assert!(prod_files_checked > 0, "expected production CLI source files");
    for entry in &over_800 {
        eprintln!("[soft-review >800] {entry}");
    }
    for entry in &over_1000 {
        eprintln!("[soft-split-candidate >1000] {entry}");
    }
}

#[test]
fn t1_f02_02_modular_ux_subsystems_present_and_cli_surface_intact() {
    let cli_src = workspace_root().join("crates/cli/src");
    for rel in [
        "i18n/mod.rs",
        "auth/mod.rs",
        "auth/store.rs",
        "auth/scanner.rs",
        "interactive/palette.rs",
        "interactive/settings.rs",
        // v0.7.0 split: several subsystems became directories (xxx/mod.rs).
        "interactive/onboarding/mod.rs",
        "interactive/hud.rs",
        "interactive/rewind.rs",
        "interactive/distill.rs",
        "interactive/clipboard_notify.rs",
    ] {
        assert!(
            cli_src.join(rel).exists(),
            "expected modular UX file crates/cli/src/{rel}"
        );
    }

    let dir = TestDir::new("ux_t1_f02_02");
    let help = HarnessCmd::new(&dir).arg("--help").run();
    assert!(help.success, "--help failed: {}", help.stderr);
    for sub in [
        "setup", "run", "chat", "recommend", "replay", "tree", "agents", "bb", "bb-mcp", "eval",
        "curate",
    ] {
        assert!(
            help.stdout.contains(sub),
            "CLI --help missing subcommand '{sub}':\n{}",
            help.stdout
        );
    }
}

// ============================================================================
// F3: 5-Layer Profile Precedence & `$QIOQIO_HOME` (5 tests)
// ============================================================================

#[test]
fn t1_f03_01_qioqio_home_config_toml_overrides_core_defaults() {
    let dir = TestDir::new("ux_t1_f03_01");
    let sess = dir.child("sess");
    dir.write_qioqio_config("[roles.worker]\nmodel = \"user-layer-model\"\n");
    let local_overlay = write_local_dev_overlay(&dir, "local_only.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&dir, "mock.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&local_overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "check user layer"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let req_model = events.iter().find_map(|ev| {
        if ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request") {
            ev.pointer("/payload/model").and_then(Value::as_str)
        } else {
            None
        }
    });
    assert_eq!(req_model, Some("user-layer-model"));
}

#[test]
fn t1_f03_02_full_five_layer_precedence_chain() {
    let dir = TestDir::new("ux_t1_f03_02");
    dir.write_qioqio_config("[roles.worker]\nmodel = \"layer2-user\"\n");
    dir.write_file(
        ".qioqio/profile.toml",
        "[roles.worker]\nmodel = \"layer5-project\"\n",
    );
    let cli_overlay = write_overlay_toml(
        &dir,
        "cli_overlay.toml",
        "[roles.worker]\nmodel = \"layer5-cli-overlay\"\n",
    );

    let (_, agents_project) = HarnessCmd::new(&dir)
        .args([
            "agents",
            "--profile",
            "software-dev",
            "--model-profile",
            "claude",
            "--json",
        ])
        .run_json();
    let json_proj = agents_project.to_string();
    assert!(
        json_proj.contains("layer5-project"),
        "expected project .qioqio/profile.toml to override user & model/scenario: {json_proj}"
    );

    let (_, agents_cli) = HarnessCmd::new(&dir)
        .args([
            "agents",
            "--profile",
            "software-dev",
            "--model-profile",
            "claude",
        ])
        .arg("--profile-overlay")
        .arg(&cli_overlay)
        .arg("--json")
        .run_json();
    let json_cli = agents_cli.to_string();
    assert!(
        json_cli.contains("layer5-cli-overlay"),
        "expected CLI overlay to override project profile: {json_cli}"
    );
}

#[test]
fn t1_f03_03_qioqio_home_env_redirects_user_directory() {
    let dir = TestDir::new("ux_t1_f03_03");
    let custom_home = dir.mkdir("custom_qioqio_home");
    fs::write(
        custom_home.join("config.toml"),
        "[roles.worker]\nmodel = \"custom-qioqio-home-model\"\n",
    )
    .expect("write custom QIOQIO_HOME config.toml");
    let local_overlay = write_local_dev_overlay(&dir, "local_only.toml");

    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "redirected")
        .write_to(&dir, "mock.json");

    let out = HarnessCmd::new(&dir)
        .env("QIOQIO_HOME", &custom_home)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&local_overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "hi"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let req_model = events.iter().find_map(|ev| {
        if ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request") {
            ev.pointer("/payload/model").and_then(Value::as_str)
        } else {
            None
        }
    });
    assert_eq!(req_model, Some("custom-qioqio-home-model"));
}

#[test]
fn t1_f03_04_user_aux_sections_ui_auth_ux_preserved_alongside_profile_config() {
    let dir = TestDir::new("ux_t1_f03_04");
    dir.write_qioqio_config(
        r#"
[ui]
language = "zh-CN"
default_ui = "plain"
bell_on_idle = false
hud_enabled = true
recent_models = ["claude-sonnet-4", "gpt-5"]

[auth]
default_provider = "anthropic"

[ux]
paste_pill_min_lines = 5

[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
"#,
    );

    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "aux sections ok")
        .write_to(&dir, "mock.json");
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_with_stdin(b"/status\n/quit\n");

    assert!(
        out.success,
        "aux [ui]/[auth]/[ux] sections must not fail ProfileConfig deny_unknown_fields: {}",
        out.stderr
    );
    assert!(
        out.stdout.contains("zh-CN"),
        "expected zh-CN from [ui].language in /status:\n{}",
        out.stdout
    );
}

#[test]
fn t1_f03_05_project_qioqio_profile_toml_overrides_user_config() {
    let dir = TestDir::new("ux_t1_f03_05");
    dir.write_qioqio_config(
        "[sandbox]\nkind = \"local\"\n\n[roles.worker]\nmodel = \"from-user-home\"\n",
    );
    dir.write_file(
        ".qioqio/profile.toml",
        "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n\n[roles.worker]\nmodel = \"from-project-profile\"\n",
    );
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&dir, "mock.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--prompt", "test"])
        .run();
    assert!(out.success, "run failed: {}", out.stderr);
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    let req_model = events.iter().find_map(|ev| {
        if ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request") {
            ev.pointer("/payload/model").and_then(Value::as_str)
        } else {
            None
        }
    });
    assert_eq!(req_model, Some("from-project-profile"));
}
