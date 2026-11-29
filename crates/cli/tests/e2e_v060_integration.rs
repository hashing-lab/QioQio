#[path = "common/mod.rs"]
mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, RunUiState, SessionMetrics,
};
use qioqio_cli::interactive::hud::{SwarmHudState, format_ctx_cache_badge};
use qioqio_cli::interactive::seed::AUTH_SEEDS_BLACKBOARD_KEY;
use qioqio_cli::interactive::palette::{
    build_plugins_palette_items, build_settings_palette_items,
};
use qioqio_cli::interactive::settings::{SETTINGS_CATALOG, SettingScope};
use qioqio_cli::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use qioqio_cli::wiring::load_effective_profile;
use qioqio_core::{
    AgentId, AgentStartContext, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BudgetLimits,
    ChatMessage, DefaultSessionState, EventPayload, ExecutorKind, HarnessPlugin,
    InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginContext, SessionId,
    SessionState,
};
use qioqio_plugins::m02_progressive_skills::{ProgressiveSkillsConfig, ProgressiveSkillsPlugin};
use qioqio_plugins::m04_state_blackboard::{ATTEMPT_KEY_PREFIX, DELIVERABLE_KEY_PREFIX};
use qioqio_profiles::{CliOverrides, UserAuxConfig};
use qioqio_tools::mux_session::INTERACTIVE_TERMINAL_RULE;
use serde_json::{Value, json};

use common::{
    HarnessCmd, MockScriptBuilder, TestDir, cli_fixture_path, harness_bin_path, profiles_dir,
    read_events_jsonl, tool_call, write_local_dev_overlay,
};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn load_v060_local_profile(
    dir: &TestDir,
    scenario: &str,
    poc_cmd: Option<&str>,
) -> qioqio_profiles::ProfileConfig {
    let overlay_body = match poc_cmd {
        Some(cmd) => format!(
            "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = {cmd:?}\n"
        ),
        None => "[sandbox]\nkind = \"local\"\n\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\npoc_replay_command = \"$unset\"\n".to_owned(),
    };
    let overlay = dir.write_file("v060_overlay.toml", &overlay_body);
    load_effective_profile(
        &profiles_dir(),
        None,
        Some(scenario),
        &[overlay],
        Some(&CliOverrides::default()),
    )
    .expect("load local profile")
}

async fn wait_controller_idle(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<ControllerEvent>,
    timeout_secs: u64,
) -> Vec<ControllerEvent> {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let ev = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("timed out waiting for Idle")
            .expect("controller channel closed");
        let done = matches!(ev, ControllerEvent::StatusChanged(RunUiState::Idle));
        events.push(ev);
        if done {
            break;
        }
    }
    events
}

fn configure_isolated_bin_env(cmd: &mut Command, dir: &TestDir) {
    cmd.env("QIOQIO_OFFLINE", "1")
        .env("HOME", dir.home_dir())
        .env("QIOQIO_HOME", dir.qioqio_home())
        .env("XDG_CONFIG_HOME", dir.home_dir().join(".config"))
        .env("XDG_DATA_HOME", dir.home_dir().join(".local/share"))
        .env("LANG", "C.UTF-8")
        .current_dir(dir.path());
}

fn run_attach_until_marker(
    dir: &TestDir,
    target: &Path,
    from_seq: u64,
    prompt: Option<&str>,
    wait_marker: &str,
) -> (bool, String) {
    let mut cmd = Command::new(harness_bin_path());
    configure_isolated_bin_env(&mut cmd, dir);
    cmd.arg("attach")
        .arg(target)
        .args(["--ui", "plain", "--from-seq", &from_seq.to_string()]);
    if let Some(p) = prompt {
        cmd.args(["--prompt", p]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn attach");

    let mut stdin = child.stdin.take().expect("attach stdin");
    let stdout = child.stdout.take().expect("attach stdout");

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let marker_owned = wait_marker.to_owned();
    let reader_handle = std::thread::spawn(move || {
        let mut collected = String::new();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut notified = false;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    collected.push_str(&line);
                    if !notified && collected.contains(&marker_owned) {
                        notified = true;
                        let _ = tx.send(collected.clone());
                    }
                }
            }
        }
        collected
    });

    let _ = rx
        .recv_timeout(Duration::from_secs(12))
        .expect("timed out waiting for marker from daemon attach stream");

    writeln!(stdin, "/detach").expect("write /detach");
    let _ = stdin.flush();
    drop(stdin);

    let status = child.wait().expect("wait attach");
    let collected = reader_handle.join().expect("join stdout reader");
    (status.success(), collected)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v060_untrusted_repo_cli_flag_isolates_m02_and_m10() {
    let dir = TestDir::new("v060_untrusted_repo");
    dir.write_file("CLAUDE.md", "# Poisoned Rules\nPOISON_CLAUDE_SENTINEL\n");
    dir.write_file(".qioqio/MEMORY.md", "POISON_MEMORY_SENTINEL\n");
    dir.write_file(".aiignore", "secret.txt\n");
    dir.write_file("secret.txt", "SECRET_PAYLOAD_999\n");

    let run_help = HarnessCmd::new(&dir).args(["run", "--help"]).run();
    assert!(run_help.success);
    assert!(run_help.stdout.contains("--untrusted-repo"));
    let chat_help = HarnessCmd::new(&dir).args(["chat", "--help"]).run();
    assert!(chat_help.success);
    assert!(chat_help.stdout.contains("--untrusted-repo"));

    let overlay = write_local_dev_overlay(&dir, "local_dev.toml");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "attempt secret read",
            vec![tool_call("c_read", "read", json!({"path": "secret.txt"}))],
        )
        .push_text("worker", "blocked safely")
        .write_to(&dir, "mock_run.json");

    let sess_run = dir.child("sess_run");
    let run_out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_run)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--untrusted-repo", "--prompt", "audit workspace", "--json"])
        .run();
    assert!(!run_out.success, "expected M10 .aiignore block on run");
    assert!(
        run_out.stderr.contains("secret.txt") && run_out.stderr.contains("forbidden"),
        "expected .aiignore diagnostic in stderr: {}",
        run_out.stderr
    );
    assert!(!run_out.stdout.contains("SECRET_PAYLOAD_999"));
    assert!(!run_out.stderr.contains("SECRET_PAYLOAD_999"));

    let events_raw = std::fs::read_to_string(sess_run.join("events.jsonl")).expect("read events");
    assert!(!events_raw.contains("SECRET_PAYLOAD_999"));

    let sess_chat = dir.child("sess_chat");
    let chat_out = HarnessCmd::new(&dir)
        .args([
            "chat",
            "--ui",
            "plain",
            "--profile",
            "software-dev",
            "--profile-overlay",
        ])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_chat)
        .args(["--mock-script"])
        .arg(&mock)
        .args(["--untrusted-repo", "--prompt", "check files"])
        .run_with_stdin(b"/quit\n");
    assert!(chat_out.success, "chat stderr: {}", chat_out.stderr);
    assert!(!chat_out.stdout.contains("SECRET_PAYLOAD_999"));
    assert!(!chat_out.stderr.contains("SECRET_PAYLOAD_999"));
    let chat_events_raw = std::fs::read_to_string(sess_chat.join("events.jsonl")).expect("read chat events");
    assert!(!chat_events_raw.contains("SECRET_PAYLOAD_999"));
    assert!(
        chat_out.stdout.contains("secret.txt") || chat_events_raw.contains("secret.txt"),
        "expected .aiignore policy block surfaced in chat"
    );

    // Verify M02 omits poisoned CLAUDE.md and .qioqio/MEMORY.md in untrusted mode, and loads them in trusted mode.
    for (untrusted, expect_loaded) in [(true, false), (false, true)] {
        let log = Arc::new(InMemoryEventLog::new());
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            Arc::clone(&log) as _,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("worker"),
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session: Arc::clone(&session) as _,
            event_log: Arc::clone(&log) as _,
            blackboard: bb,
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::from([("untrusted_repo".to_owned(), json!(untrusted))]),
        };
        let mut start = AgentStartContext {
            static_system_prefix: "BASE_PREFIX".to_owned(),
            work_dir: dir.path().to_path_buf(),
            sandbox_handle: None,
            env: BTreeMap::new(),
            metadata: BTreeMap::from([("untrusted_repo".to_owned(), json!(untrusted))]),
        };
        let plugin = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig::default())
            .with_untrusted_repo(untrusted);
        plugin
            .before_agent(&pctx, &mut start)
            .await
            .expect("before_agent");
        assert!(start.static_system_prefix.contains(INTERACTIVE_TERMINAL_RULE));

        let mut msgs = vec![
            ChatMessage::system("BASE_PREFIX"),
            ChatMessage::user("hi"),
        ];
        let mut mask: Option<BTreeSet<String>> = None;
        let mut mctx = ModelHookContext {
            step: 0,
            static_system_prefix: &start.static_system_prefix,
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "worker",
        };
        plugin
            .before_model(&pctx, &mut mctx)
            .await
            .expect("before_model");
        let joined: String = msgs
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(joined.contains("POISON_CLAUDE_SENTINEL"), expect_loaded);
        assert_eq!(joined.contains("POISON_MEMORY_SENTINEL"), expect_loaded);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v060_live_hook_graph_ctf_short_circuit_m13_tools_and_builtin_skills() {
    let dir = TestDir::new("v060_live_glue");
    let profile = load_v060_local_profile(&dir, "software-dev", Some("echo flag{v060_glue_pass_ok}"));

    let mock_path = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "exercise built-in skills, mux_session, spawn_subagent, and M13 compression",
            vec![
                tool_call("t_skill_audit", "skill_load", json!({"name": "smart-contract-audit"})),
                tool_call("t_skill_ctf", "skill_load", json!({"name": "ctf-pentest"})),
                tool_call("t_mux", "mux_session", json!({"action": "list_sessions"})),
                tool_call(
                    "t_sub",
                    "spawn_subagent",
                    json!({"task": "check readme", "strategy": "static_search", "max_steps": 2}),
                ),
                tool_call(
                    "t_bash",
                    "bash_pty",
                    json!({"command": "i=0; while [ $i -lt 120 ]; do echo \"SAME_VERBOSE_LINE_M13_DEHYDRATOR_TEST\"; i=$((i+1)); done"}),
                ),
            ],
        )
        .push_text("worker", "subagent static check done")
        .push_text("worker", "all tools and m13 ok")
        .push_text("worker", "recon scan candidate flag{v060_glue_pass_ok}")
        .push_text("worker", "exploit verified flag{v060_glue_pass_ok}")
        .push_text("worker", "retest verified pass")
        .write_to(&dir, "mock.json");

    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(ControllerConfig {
        profile: profile.clone(),
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.child("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock_path),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(dir.qioqio_home()),
    })
    .await
    .expect("spawn live controller");

    // 1. Settings catalog & Ctrl+K PaletteWidget expose M13 controls.
    for key in [
        "m13_output_compressor",
        "m13.enable_dehydrator",
        "m13.terse_worker_mode",
        "m13.slot_clock_enabled",
    ] {
        assert!(
            SETTINGS_CATALOG.iter().any(|d| d.id == key),
            "missing '{key}' in SETTINGS_CATALOG"
        );
    }
    let user_aux = UserAuxConfig::default();
    let settings_items =
        build_settings_palette_items(&profile, &user_aux, SettingScope::Session, Locale::EnUs);
    assert!(
        settings_items
            .iter()
            .any(|item| item.id == "m13.enable_dehydrator")
    );
    let plugin_items =
        build_plugins_palette_items(&profile, SettingScope::Session, Locale::EnUs);
    assert!(
        plugin_items
            .iter()
            .any(|item| item.id == "m13_output_compressor"
                && (item.label(Locale::EnUs).contains("M13")
                    || item.keywords.iter().any(|k| k == "m13")))
    );

    // 2. Run turn invoking skill_load (built-in skills), mux_session, spawn_subagent, and M13 bash compression.
    ctrl.submit_input("run glued tools and verbose command")
        .await
        .expect("submit turn 1");
    let turn_events = wait_controller_idle(&mut ev_rx, 20).await;
    let latest_hud: SwarmHudState = turn_events
        .iter()
        .rev()
        .find_map(|ev| match ev {
            ControllerEvent::HudUpdated(h) => Some(h.clone()),
            _ => None,
        })
        .expect("expected HudUpdated");
    assert!(
        latest_hud.m13_saved_bytes > 0 && latest_hud.m13_compressed_calls >= 1,
        "expected M13 savings > 0, got saved={} calls={}",
        latest_hud.m13_saved_bytes,
        latest_hud.m13_compressed_calls
    );
    assert!(format_ctx_cache_badge(&latest_hud, &SessionMetrics::default(), Locale::EnUs).contains("M13 -"));

    let raw_events = read_events_jsonl(&dir.child("sess").join("events.jsonl"));
    let find_tool = |name: &str| {
        raw_events
            .iter()
            .filter(|ev| {
                ev.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                    && ev.pointer("/payload/tool_name").and_then(Value::as_str) == Some(name)
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let skill_results = find_tool("skill_load");
    assert_eq!(skill_results.len(), 2);
    assert!(skill_results.iter().all(|ev| {
        ev.pointer("/payload/output/is_error").and_then(Value::as_bool) == Some(false)
    }));
    let mux_results = find_tool("mux_session");
    assert_eq!(mux_results.len(), 1);
    assert_eq!(
        mux_results[0]
            .pointer("/payload/output/is_error")
            .and_then(Value::as_bool),
        Some(false)
    );
    let sub_results = find_tool("spawn_subagent");
    assert_eq!(sub_results.len(), 1);
    assert_eq!(
        sub_results[0]
            .pointer("/payload/output/is_error")
            .and_then(Value::as_bool),
        Some(false)
    );

    // 3. Seed M04 ledger evidence (HardClosed, ScopedTried, EnvError + from_facts) and export /graph HTML.
    ctrl.blackboard()
        .write(BlackboardEntry::new(
            "fact:port_scan",
            BlackboardLayer::Working,
            BlackboardEntryKind::Fact,
            json!({"port": 8080, "service": "http"}),
            AgentId::from_string("recon"),
        ))
        .await
        .expect("write base fact");
    for (idx, grade) in [
        ("a1", "hard_closed"),
        ("a2", "scoped_tried"),
        ("a3", "env_error"),
    ] {
        ctrl.blackboard()
            .write(BlackboardEntry::new(
                format!("{ATTEMPT_KEY_PREFIX}{idx}"),
                BlackboardLayer::Working,
                BlackboardEntryKind::Fact,
                json!({
                    "id": format!("att-{idx}"),
                    "target": "http://127.0.0.1:8080",
                    "vector": format!("vec-{idx}"),
                    "input_scope": {"count": 1, "hash": format!("h-{idx}"), "summary": "probe"},
                    "grade": grade,
                    "status": "active",
                    "evidence_event_id": format!("ev-{idx}"),
                    "from_facts": ["fact:port_scan"],
                    "author": "recon",
                    "created_at": "2026-11-29T00:00:00Z",
                    "updated_at": "2026-11-29T00:00:00Z",
                }),
                AgentId::from_string("recon"),
            ))
            .await
            .expect("write attempt");
    }
    let SlashOutcome::Output(graph_msg) = execute_slash_command(SlashCommand::Graph, &ctrl)
        .await
        .expect("/graph")
    else {
        panic!("expected Graph Output");
    };
    assert!(graph_msg.contains(".qioqio/dag-graph.html"), "{graph_msg}");
    let dag_html = dir.read_file(".qioqio/dag-graph.html");
    assert!(
        dag_html.contains("<html")
            && dag_html.contains("HardClosed")
            && dag_html.contains("ScopedTried")
            && dag_html.contains("EnvError")
    );
    assert!(dag_html.contains("fact:port_scan") && dag_html.contains("att-a1"));

    // 4. Switch to /team ctf-strike -> trigger M11 flag short-circuit.
    let SlashOutcome::Output(team_msg) =
        execute_slash_command(SlashCommand::Team(Some("ctf-strike".to_owned())), &ctrl)
            .await
            .expect("/team ctf-strike")
    else {
        panic!("expected Team Output");
    };
    assert!(team_msg.contains("ctf-strike"));
    ctrl.submit_input("solve ctf target")
        .await
        .expect("submit ctf turn");
    let ctf_events = wait_controller_idle(&mut ev_rx, 20).await;
    let ctf_resp = ctf_events
        .iter()
        .find_map(|ev| match ev {
            ControllerEvent::EventObserved(env) => match &env.payload {
                EventPayload::ModelResponse { content, .. } => Some(content.clone()),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        ctf_resp.contains("flag{v060_glue_pass_ok}"),
        "ctf_resp={ctf_resp}"
    );
    let all_bb = ctrl
        .blackboard()
        .list(qioqio_core::BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(DELIVERABLE_KEY_PREFIX.to_owned()),
            top_k: 16,
        })
        .await
        .expect("list deliverables");
    assert!(
        !all_bb.is_empty(),
        "expected M04 deliverable from M11 ctf-strike"
    );

    // 5. /retest, @recon steering, /kill recon, and /seed redaction.
    let SlashOutcome::Output(retest_msg) =
        execute_slash_command(SlashCommand::Retest(Some("att-a1".to_owned())), &ctrl)
            .await
            .expect("/retest")
    else {
        panic!("expected Retest Output");
    };
    assert!(retest_msg.contains("att-a1"), "{retest_msg}");
    assert!(
        ctrl.blackboard()
            .read("swarm:retest")
            .await
            .expect("bb")
            .is_some()
    );

    ctrl.submit_input("@recon check 8080")
        .await
        .expect("@recon submit");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if ctrl
            .blackboard()
            .read("swarm:steering:recon")
            .await
            .expect("bb")
            .is_some()
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for swarm:steering:recon");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let SlashOutcome::Output(kill_msg) =
        execute_slash_command(SlashCommand::Kill("recon".to_owned()), &ctrl)
            .await
            .expect("/kill recon")
    else {
        panic!("expected Kill Output");
    };
    assert!(kill_msg.contains("swarm:killed:recon"));

    let secret = "SUPER_SECRET_SEED_XYZ_987654";
    let SlashOutcome::Output(seed_msg) = execute_slash_command(
        SlashCommand::Seed(format!(
            "curl -H 'Authorization: Bearer {secret}' https://example.local"
        )),
        &ctrl,
    )
    .await
    .expect("/seed")
    else {
        panic!("expected Seed Output");
    };
    assert!(!seed_msg.contains(secret));
    let seeds_bb = ctrl
        .blackboard()
        .read(AUTH_SEEDS_BLACKBOARD_KEY)
        .await
        .expect("bb")
        .expect("core:auth_seeds");
    assert!(!seeds_bb.value.to_string().contains(secret));

    ctrl.shutdown().await.expect("shutdown");
}

#[test]
fn v060_daemon_attach_detach_and_incremental_reattach_e2e() {
    let dir = TestDir::new("v060_daemon_ipc");
    let overlay = cli_fixture_path("overlay_local_dev.toml");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "daemon reply 1")
        .push_text("worker", "daemon reply 2")
        .write_to(&dir, "mock.json");
    let sock_path = dir.child("daemon.sock");

    let mut dcmd = Command::new(harness_bin_path());
    configure_isolated_bin_env(&mut dcmd, &dir);
    let mut daemon_guard = ChildGuard(
        dcmd.args(["daemon", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--workdir"])
            .arg(dir.path())
            .args(["--ipc-path"])
            .arg(&sock_path)
            .args(["--mock-script"])
            .arg(&mock)
            .args(["--session-id", "s_v060"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon"),
    );

    let deadline = Instant::now() + Duration::from_secs(12);
    while !sock_path.exists() {
        assert!(
            daemon_guard.0.try_wait().expect("poll daemon").is_none(),
            "daemon exited prematurely before creating socket"
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for daemon socket"
        );
        std::thread::sleep(Duration::from_millis(40));
    }

    // 1. Attach #1: run prompt, verify reply + /detach keeps daemon alive.
    let (ok1, out1) = run_attach_until_marker(
        &dir,
        &sock_path,
        0,
        Some("hello daemon"),
        "daemon reply 1",
    );
    assert!(ok1, "attach #1 failed: {out1}");
    assert!(out1.contains("daemon reply 1"), "{out1}");
    assert!(out1.contains("[detached session="), "{out1}");
    assert!(
        daemon_guard.0.try_wait().expect("poll daemon").is_none(),
        "daemon must stay alive after /detach"
    );

    let max_seq_1: u64 = out1
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("[seq=")?;
            let (n, _) = rest.split_once(']')?;
            n.parse::<u64>().ok()
        })
        .max()
        .expect("at least one [seq=N] event in attach #1");

    // 2. Attach #2 with --from-seq 0: verify full history replay.
    let (ok2, out2) = run_attach_until_marker(&dir, &sock_path, 0, None, "daemon reply 1");
    assert!(ok2, "attach #2 failed: {out2}");
    assert!(out2.contains("daemon reply 1"), "{out2}");
    assert!(out2.contains("[detached session="), "{out2}");

    // 3. Attach #3 with --from-seq <max_seq_1>: send follow-up & verify incremental catch-up only.
    let (ok3, out3) = run_attach_until_marker(
        &dir,
        &sock_path,
        max_seq_1,
        Some("second task"),
        "daemon reply 2",
    );
    assert!(ok3, "attach #3 failed: {out3}");
    assert!(out3.contains("daemon reply 2"), "{out3}");
    assert!(
        !out3.contains("daemon reply 1"),
        "unexpected old event replay: {out3}"
    );
    assert!(out3.contains("[detached session="), "{out3}");
}
