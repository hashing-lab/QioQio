use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use qioqio_core::SessionId;
use qioqio_daemon::local_session::*;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("qioqio-desktop-parity-{}", SessionId::new()));
        std::fs::create_dir_all(root.join("work")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        Self(root)
    }

    fn work(&self) -> PathBuf {
        self.0.join("work")
    }

    fn session(&self) -> PathBuf {
        self.0.join("session")
    }

    fn script(&self, turns: Vec<Value>) -> PathBuf {
        let path = self.0.join("mock.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "schema_version": 1, "turns": turns
            }))
            .unwrap(),
        )
        .unwrap();
        path
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn response(content: &str, calls: Vec<Value>) -> Value {
    json!({
        "role": "worker", "action": "response", "response": {
            "model": "mock-model",
            "content": content,
            "finish_reason": if calls.is_empty() { "stop" } else { "tool_calls" },
            "tool_calls": calls,
            "usage": { "input_tokens": 15, "output_tokens": 5 },
        },
    })
}

fn tool(id: &str, name: &str, arguments: Value) -> Value {
    json!({ "call_id": id, "name": name, "arguments": arguments })
}

async fn host(
    workspace: &Workspace,
    action: LocalSessionAction,
    work_mode: LocalWorkMode,
    script: Option<&Path>,
    approve: impl FnMut(&LocalApproval) -> Option<usize>,
) -> Vec<Value> {
    host_with_input(workspace, action, work_mode, script, approve, |_| Vec::new(), 0).await
}

async fn host_with_input(
    workspace: &Workspace,
    action: LocalSessionAction,
    work_mode: LocalWorkMode,
    script: Option<&Path>,
    mut approve: impl FnMut(&LocalApproval) -> Option<usize>,
    mut on_frame: impl FnMut(&Value) -> Vec<LocalSessionInput>,
    delay_ms: u64,
) -> Vec<Value> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    command
        .args(["chat", "--ui", "desktop-stdio", "--workdir"])
        .arg(workspace.work())
        .arg("--session-dir")
        .arg(workspace.session())
        .env("QIOQIO_HOME", workspace.0.join("home"))
        .env("QIOQIO_NO_CONFIG", "1")
        .env("QIOQIO_OFFLINE", "1")
        .env_remove("QIOQIO_BLACKBOARD_PATH")
        .env_remove("QIOQIO_UNTRUSTED_REPO")
        .env_remove("QIOQIO_ADAPTIVE_PLUGINS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if delay_ms > 0 { command.env("QIOQIO_MOCK_RESPONSE_DELAY_MS", delay_ms.to_string()); }
    if let Some(script) = script {
        command.arg("--mock-script").arg(script);
    }
    let overlay = workspace.work().join(".qioqio/profile.toml");
    if overlay.is_file() {
        command.arg("--profile-overlay").arg(overlay);
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let send = |payload: Value| format!("{payload}\n").into_bytes();
    stdin
        .write_all(&send(
            serde_json::to_value(LocalSessionStart {
                action,
                work_mode,
                previous_scenario: None,
            })
            .unwrap(),
        ))
        .await
        .unwrap();
    let frames = tokio::time::timeout(Duration::from_secs(20), async {
        let mut frames = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            let frame: Value =
                serde_json::from_str(&line).unwrap_or_else(|_| panic!("non-JSON stdout: {line}"));
            if let Ok(LocalSessionOutput::LocalApproval { approval }) =
                serde_json::from_value(frame.clone())
            {
                let choice = approve(&approval);
                stdin
                    .write_all(&send(
                        serde_json::to_value(LocalSessionInput::Resolve {
                            request_id: approval.id,
                            choice,
                            answer: None,
                        })
                        .unwrap(),
                    ))
                    .await
                    .unwrap();
            }
            for input in on_frame(&frame) {
                stdin.write_all(&send(serde_json::to_value(input).unwrap())).await.unwrap();
            }
            frames.push(frame);
        }
        frames
    })
    .await
    .expect("session finished");
    let output = child.wait_with_output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(frames.last().unwrap()["type"], "local_done");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("prefix_mutation"));
    frames
}

fn status(frames: &[Value]) -> LocalSessionStatus {
    frames
        .iter()
        .rev()
        .find(|frame| frame["type"] == "local_status")
        .map(|frame| serde_json::from_value(frame["status"].clone()).unwrap())
        .unwrap()
}

fn result<'a>(frames: &'a [Value], name: &str) -> &'a Value {
    frames
        .iter()
        .find(|item| item["type"] == "tool_result" && item["name"] == name)
        .unwrap_or_else(|| panic!("missing {name} result"))
}

fn turn(prompt: impl Into<String>) -> LocalSessionAction {
    LocalSessionAction::Turn {
        prompt: prompt.into(),
        client_msg_id: None,
    }
}

#[tokio::test]
async fn minimal_to_infinity_keeps_prefix_and_shares_blackboard_with_delegation() {
    let ws = Workspace::new();
    std::fs::create_dir_all(ws.work().join(".qioqio")).unwrap();
    std::fs::write(
        ws.work().join(".qioqio/profile.toml"),
        concat!(
            "[model]\nclassifier_model = \"mock-fast\"\n",
            "[plugins.config.m07_deterministic_verifier]\n",
            "stop_verify_commands = [\"test -f README.preview\"]\n",
        ),
    )
    .unwrap();
    std::fs::create_dir_all(ws.session()).unwrap();
    let cell_key = "frontier/cell/docs/review";
    let cell = qioqio_plugins::m14_frontier_ledger::FrontierCell {
        cell_key: cell_key.to_owned(),
        surface_key: "README.md".to_owned(),
        dimension: "documentation review".to_owned(),
        path_prefix: "docs".to_owned(),
        state: qioqio_plugins::m14_frontier_ledger::FrontierCellState::Verified {
            evidence_event_id: "previous-review".to_owned(),
        },
        base_priority: 1.0,
        is_decoy_candidate: false,
        trust: qioqio_plugins::m14_frontier_ledger::FrontierTrust::Confirmed,
        consecutive_scoped_strikes: 0,
        zero_gain_streak: 0,
        circuit_broken: false,
        circuit_break_reason: None,
        last_fact_version: None,
        evidence_event_id: None,
        meta: None,
        tried_scopes: Vec::new(),
        reopen_reason: None,
        canonical_dimension: None,
        intent_tags: Default::default(),
        sub_anchors: Default::default(),
        linked_evidence_ids: Default::default(),
        wait_condition: Default::default(),
        priority_tier: None,
        active_boosts: Vec::new(),
        created_at_version: 0,
        reopened_at_version: 0,
        reopen_count: 0,
        closure_proof: Default::default(),
        closure_origin: Default::default(),
        closed_at_version: 0,
        last_priority_breakdown: None,
        ledger_version: 0,
        updated_at: "2026-01-01T00:00:00Z".parse().unwrap(),
    };
    let legacy_note = json!({
        "key": "docs/legacy", "owner": "user", "status": "active",
        "value": "Notes from a previous Desktop version", "ts": "2026-01-01T00:00:00Z",
    });
    let stored_cell = json!({
        "op": "write", "ts": "2026-01-01T00:00:00Z",
        "entry": qioqio_core::BlackboardEntry::new(
            cell_key, qioqio_core::BlackboardLayer::Working, qioqio_core::BlackboardEntryKind::Hint,
            serde_json::to_value(cell).unwrap(), qioqio_core::AgentId::from_string("reviewer"),
        ),
    });
    std::fs::write(
        ws.session().join("blackboard.jsonl"),
        format!("{legacy_note}\n{stored_cell}\n"),
    )
    .unwrap();
    let script = ws.script(vec![
        response("", vec![tool("s1", "switch_scenario", json!({
            "scenario": "infinity", "reason": "review the workspace documentation",
        }))]),
        response("", vec![tool("b1", "bb_write", json!({
            "key": "docs/review", "kind": "finding", "value": "The example needs an explanation",
        }))]),
        response("", vec![tool("a1", "spawn_subagent", json!({
            "executor": "native", "strategy": "static_search", "task": "Check the shared documentation note",
        }))]),
        response("", vec![tool("b2", "bb_read", json!({ "key": "docs/review" }))]),
        response("The note is shared.", vec![]),
        response("", vec![tool("h1", "harness_status", json!({ "section": "modules" }))]),
        response("", vec![tool("b3", "bb_write", json!({
            "key": "docs/format", "kind": "fact", "value": "Documentation uses Markdown",
        }))]),
        response("", vec![tool("w1", "write", json!({
            "path": "README.preview", "content": "Documentation preview",
        }))]),
        response("Review complete.", vec![]),
    ]);
    let frames = host(
        &ws,
        turn("Review the documentation."),
        LocalWorkMode::Act,
        Some(&script),
        |_| panic!("an upgrade and read-only delegation require no approval"),
    )
    .await;
    let initial = status(&frames[..1]);
    assert_eq!(initial.scenario, "minimal");
    assert_eq!(initial.enabled_modules.len(), 5);
    let active = status(&frames);
    assert_eq!(active.scenario, "infinity");
    assert_eq!(active.enabled_modules.len(), 13);
    assert_eq!(active.findings_count, 1);
    assert_eq!(active.facts_count, 1);
    assert_eq!((active.frontier_covered, active.frontier_total), (1, 1));
    assert!(!active.prefix_guard_epochs.is_empty());
    assert!(active.prefix_guard_epochs.iter().all(|epoch| *epoch == 0));
    assert_eq!(result(&frames, "spawn_subagent")["is_error"], false);
    assert!(
        frames
            .iter()
            .any(|frame| frame["type"] == "subagent_progress"
                && frame["call_id"] == "a1"
                && frame["step"] == 1)
    );
    assert!(
        frames
            .iter()
            .any(|frame| frame["type"] == "local_blackboard_mutation"
                && frame["kind"] == "finding"
                && frame["key"] == "docs/review")
    );
    assert!(ws.session().join(".spills").is_dir());
    let persisted = host(
        &ws,
        LocalSessionAction::ReadBlackboard,
        LocalWorkMode::Act,
        None,
        |_| panic!("read-only blackboard query"),
    )
    .await;
    assert_eq!(status(&persisted).scenario, "infinity");
    assert!(persisted.iter().any(|frame| {
        frame["entries"].as_array().is_some_and(|entries| {
            entries.iter().any(|entry| entry["key"] == "docs/review")
                && entries.iter().any(|entry| entry["key"] == "docs/legacy")
        })
    }));

    let events = std::fs::read_to_string(ws.session().join("events.jsonl")).unwrap();
    assert!(events.contains("\"verifier\":\"m07_deterministic_verifier\",\"passed\":true"));

    let next = ws.script(vec![response("The session resumed.", vec![])]);
    host(
        &ws,
        turn("Continue reviewing."),
        LocalWorkMode::Act,
        Some(&next),
        |_| panic!("no approval for a text response"),
    )
    .await;
    let trace = std::fs::read_to_string(ws.session().join("llm_trace.jsonl")).unwrap();
    assert!(
        trace
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(
                |line| line["role"] == "subagent-worker" && line["request"]["model"] == "mock-fast"
            )
    );
    let requests: Vec<Value> = trace
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|line: &Value| line["role"] == "worker")
        .collect();
    assert!(requests.len() >= 5);
    assert!(
        requests
            .iter()
            .all(|line| line["request"]["prefix_hash"] == requests[0]["request"]["prefix_hash"])
    );
    assert!(requests.iter().any(|line| {
        line["request"]["messages"]
            .to_string()
            .contains("<harness_hud ")
    }));
    assert!(requests.iter().any(|line| {
        line["request"]["messages"]
            .to_string()
            .contains("review how the new evidence affects earlier findings")
    }));
}

#[tokio::test]
async fn defensive_cyber_quarantines_workspace_skills_and_approves_downgrades_manually() {
    let ws = Workspace::new();
    let skill_dir = ws.work().join("skills/workspace-only");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"),
        "---\nname: workspace-only\ndescription: Workspace-only instructions\n---\nQuarantined marker 3389.").unwrap();
    let script = ws.script(vec![
        response(
            "",
            vec![tool(
                "s1",
                "switch_scenario",
                json!({
                    "scenario": "cyber", "reason": "review local dependency configuration",
                }),
            )],
        ),
        response(
            "",
            vec![tool("s2", "harness_status", json!({ "section": "all" }))],
        ),
        response("Local review started.", vec![]),
    ]);
    let frames = host(
        &ws,
        turn("Review local dependency configuration."),
        LocalWorkMode::Act,
        Some(&script),
        |_| panic!("upgrading restrictions needs no prompt"),
    )
    .await;
    assert_eq!(status(&frames).scenario, "cyber");
    let trace = std::fs::read_to_string(ws.session().join("llm_trace.jsonl")).unwrap();
    let last: Value = serde_json::from_str(trace.lines().last().unwrap()).unwrap();
    let visible = last["request"]["visible_tools"].as_array().unwrap();
    assert!(
        visible.contains(&json!("bash_pty")),
        "Desktop cyber scenario must expose bash_pty by default: {visible:?}"
    );
    assert!(
        !visible.contains(&json!("pump_frontier_wave")),
        "hosted desktop session must still hide frontier pump"
    );
    assert!(
        !last["request"]["messages"]
            .to_string()
            .contains("workspace-only")
    );
    assert!(
        status(&frames)
            .prefix_guard_epochs
            .iter()
            .all(|epoch| *epoch == 0)
    );

    let request = || LocalSessionAction::SwitchScenario {
        scenario: "minimal".to_owned(),
    };
    let denied = host(&ws, request(), LocalWorkMode::Auto, None, |approval| {
        assert!(approval.high_risk);
        assert_eq!(approval.tool.as_deref(), Some("switch_scenario"));
        assert_ne!(approval.default_choice, approval.allow_once_choice);
        None
    })
    .await;
    assert_eq!(status(&denied).scenario, "cyber");
    assert!(!status(&denied).scenario_locked_by_user);
    let allowed = host(&ws, request(), LocalWorkMode::Auto, None, |approval| {
        assert!(approval.high_risk);
        approval.allow_once_choice
    })
    .await;
    assert_eq!(status(&allowed).scenario, "minimal");
    assert!(status(&allowed).scenario_locked_by_user);
}

#[tokio::test]
async fn explicit_read_grants_survive_restart_while_plan_and_high_risk_are_enforced() {
    let ws = Workspace::new();
    let outside = ws.0.join("outside.txt");
    std::fs::write(&outside, "paragraph from a sibling directory\n").unwrap();
    std::fs::write(ws.work().join(".env"), "PARITY_FIXTURE=placeholder\n").unwrap();
    let script = ws.script(vec![
        response("", vec![tool("r1", "read", json!({ "path": outside }))]),
        response("Read complete.", vec![]),
    ]);
    let first = host(
        &ws,
        turn("Summarize @../outside.txt"),
        LocalWorkMode::Act,
        Some(&script),
        |_| panic!("an explicit read grant does not need approval"),
    )
    .await;
    assert_eq!(result(&first, "read")["is_error"], false);
    let second = host(
        &ws,
        turn("Read the same file again."),
        LocalWorkMode::Act,
        Some(&script),
        |_| panic!("the session already granted this read"),
    )
    .await;
    assert_eq!(result(&second, "read")["is_error"], false);

    let script = ws.script(vec![
        response(
            "",
            vec![tool(
                "w0",
                "write",
                json!({
                    "path": outside, "content": "new paragraph",
                }),
            )],
        ),
        response("External write handled.", vec![]),
    ]);
    let mut standard_prompts = 0;
    let denied = host(
        &ws,
        turn("Update the file from the reference."),
        LocalWorkMode::Act,
        Some(&script),
        |approval| {
            assert!(!approval.high_risk);
            standard_prompts += 1;
            None
        },
    )
    .await;
    assert_eq!(standard_prompts, 1);
    assert_eq!(result(&denied, "write")["is_error"], true);
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "paragraph from a sibling directory\n"
    );
    let auto = host(
        &ws,
        turn("Update the file."),
        LocalWorkMode::Auto,
        Some(&script),
        |_| panic!("Auto handles a standard workspace grant"),
    )
    .await;
    assert_eq!(
        result(&auto, "write")["is_error"],
        false,
        "{}",
        result(&auto, "write")
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "new paragraph");

    let script = ws.script(vec![
        response(
            "",
            vec![tool(
                "w1",
                "write",
                json!({ "path": "blocked.txt", "content": "leave no edit" }),
            )],
        ),
        response("Plan drafted.", vec![]),
    ]);
    let planned = host(
        &ws,
        turn("Draft the plan."),
        LocalWorkMode::Plan,
        Some(&script),
        |_| panic!("Plan mode blocks the attempted write"),
    )
    .await;
    assert_eq!(status(&planned).work_mode, LocalWorkMode::Plan);
    assert_eq!(result(&planned, "write")["is_error"], true);
    assert!(!ws.work().join("blocked.txt").exists());

    let script = ws.script(vec![
        response("", vec![tool("r2", "read", json!({ "path": ".env" }))]),
        response("The credential request was declined.", vec![]),
    ]);
    let mut prompts = 0;
    let guarded = host(
        &ws,
        turn("Check the configuration."),
        LocalWorkMode::Auto,
        Some(&script),
        |approval| {
            prompts += 1;
            assert!(approval.high_risk);
            assert_ne!(approval.default_choice, approval.allow_once_choice);
            None
        },
    )
    .await;
    assert_eq!(prompts, 1);
    assert_eq!(status(&guarded).work_mode, LocalWorkMode::Auto);
    assert_eq!(result(&guarded, "read")["is_error"], true);
}

#[tokio::test]
async fn full_access_work_mode_bypasses_high_risk_approval_prompts() {
    let ws = Workspace::new();
    std::fs::write(ws.work().join(".env"), "FULL_ACCESS_FIXTURE=ok\n").unwrap();
    let script = ws.script(vec![
        response("", vec![tool("r_full", "read", json!({ "path": ".env" }))]),
        response("Read .env without prompts.", vec![]),
    ]);
    let full = host(
        &ws,
        turn("Inspect .env directly."),
        LocalWorkMode::FullAccess,
        Some(&script),
        |approval| panic!("FullAccess mode must bypass approval prompts, got {approval:?}"),
    )
    .await;
    assert_eq!(status(&full).work_mode, LocalWorkMode::FullAccess);
    assert_eq!(result(&full, "read")["is_error"], false);
}

#[tokio::test]
async fn skill_contracts_and_redacted_spills_use_the_shared_host_pipeline() {
    let ws = Workspace::new();
    let skill_dir = ws.work().join("skills/review-guide");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        concat!(
            "---\nname: review-guide\ndescription: Local review workflow\n",
            "unlock_tools: [mux_session]\nforbid_cmd_regex: [PARITY_BLOCKED_MARKER]\n",
            "---\nDynamic review instructions 45219.\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(ws.work().join(".qioqio")).unwrap();
    std::fs::write(
        ws.work().join(".qioqio/profile.toml"),
        "[plugins.config.m13_output_compressor]\nmin_compress_bytes = 32\nmin_spill_bytes = 128\n",
    )
    .unwrap();
    let sentinel = "fixture-token-redact-152a94b6";
    std::fs::write(ws.work().join(".env"), format!("API_TOKEN={sentinel}\n")).unwrap();
    std::fs::write(
        ws.work().join("report.log"),
        format!("Document line {sentinel}\n").repeat(40),
    )
    .unwrap();
    let script = ws.script(vec![
        response(
            "",
            vec![tool(
                "b1",
                "bash_pty",
                json!({ "command": "printf PARITY_BLOCKED_MARKER" }),
            )],
        ),
        response(
            "",
            vec![tool(
                "b2",
                "bash_pty",
                json!({ "command": "cat report.log" }),
            )],
        ),
        response("Read the report.", vec![]),
    ]);
    let frames = host(
        &ws,
        turn("@skill:review-guide read the local report"),
        LocalWorkMode::Act,
        Some(&script),
        |_| panic!("read-only report fixture"),
    )
    .await;
    let blocked = frames
        .iter()
        .find(|frame| frame["type"] == "tool_result" && frame["call_id"] == "b1")
        .unwrap();
    assert_eq!(blocked["is_error"], true);
    assert!(
        blocked["output"]
            .as_str()
            .unwrap()
            .contains("PARITY_BLOCKED_MARKER")
    );
    let trace = std::fs::read_to_string(ws.session().join("llm_trace.jsonl")).unwrap();
    let first: Value = serde_json::from_str(trace.lines().next().unwrap()).unwrap();
    let messages = first["request"]["messages"].to_string();
    assert!(messages.contains("Dynamic review instructions 45219."));
    assert!(messages.contains("sha256"));
    assert!(
        first["request"]["visible_tools"]
            .as_array()
            .unwrap()
            .contains(&json!("mux_session"))
    );
    assert!(!trace.contains(sentinel));
    let spills: Vec<_> = std::fs::read_dir(ws.session().join(".spills"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(!spills.is_empty());
    for spill in spills {
        assert!(!std::fs::read_to_string(spill).unwrap().contains(sentinel));
    }
}

#[tokio::test]
async fn desktop_child_receipt_requires_the_delegated_native_session() {
    let ws = Workspace::new();
    std::fs::write(ws.work().join("README.md"), "Documentation index").unwrap();
    let script = ws.script(vec![
        response("", vec![tool("switch", "switch_scenario", json!({
            "scenario": "infinity", "reason": "Review project documentation"
        }))]),
        response("", vec![tool("docs", "spawn_subagent", json!({
            "executor": "native", "strategy": "static_search", "task": "Review the documentation index"
        }))]),
        response("", vec![tool("first", "read", json!({"path": "README.md"}))]),
        response("", vec![tool("second", "read", json!({"path": "README.md"}))]),
        response("Index reviewed.", vec![]),
        response("Review complete.", vec![]),
    ]);
    let note = "Only the documentation child should see 43108";
    let mut child = None;
    let frames = host_with_input(
        &ws,
        turn("Review the documentation."),
        LocalWorkMode::Act,
        Some(&script),
        |_| panic!("unexpected approval"),
        |frame| {
            if frame["type"] != "local_child" || child.is_some() {
                return vec![];
            }
            assert_eq!(frame["call_id"], "docs");
            assert_eq!(frame["writable"], true);
            let session = frame["session_id"].as_str().unwrap().to_owned();
            assert_ne!(session, "docs");
            child = Some(session.clone());
            let msg = |id: String, request: &str| LocalSessionInput::MessageChild {
                session_id: id,
                request_id: request.into(),
                message: note.into(),
            };
            vec![
                msg("docs".into(), "wrong-call"),
                msg("worker".into(), "wrong-role"),
                msg(session, "ok"),
            ]
        },
        90,
    )
    .await;
    let id = child.unwrap();
    let receipts: Vec<_> = frames
        .iter()
        .filter(|f| f["type"] == "local_child_receipt")
        .collect();
    assert_eq!(receipts.len(), 4, "{receipts:?}");
    assert_eq!(receipts[0]["delivery"], "unavailable");
    assert_eq!(receipts[1]["delivery"], "unavailable");
    for receipt in &receipts[2..] {
        assert_eq!(receipt["session_id"], id);
        assert_eq!(receipt["request_id"], "ok");
    }
    assert_eq!(receipts[2]["delivery"], "queued");
    assert_eq!(receipts[3]["delivery"], "received");
    assert!(frames.iter().any(|f| f["type"] == "local_child_activity"
        && f["session_id"] == id
        && f["tool"] == "read"
        && f["failed"] == false));
    assert!(
        frames.iter().any(|f| f["type"] == "local_child_transcript"
            && f["session_id"] == id
            && f["kind"] == "prompt"
            && f["text"]
                .as_str()
                .is_some_and(|t| t.contains("Review the documentation index"))),
        "missing native child prompt transcript in frames"
    );
    assert!(
        frames.iter().any(|f| f["type"] == "local_child_transcript"
            && f["session_id"] == id
            && f["kind"] == "assistant"
            && f["text"]
                .as_str()
                .is_some_and(|t| t.contains("Index reviewed."))),
        "missing native child assistant transcript in frames"
    );
    assert_eq!(
        frames
            .iter()
            .filter(|f| f["type"] == "tool_call" && f["name"] == "spawn_subagent")
            .count(),
        1
    );
    let parent_log = std::fs::read_to_string(ws.session().join("events.jsonl")).unwrap();
    assert!(!parent_log.contains(note));
    eprintln!("Verified child {id} received the message without a parent history entry.");
}

fn mock_acp_fixture_path() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/mock_acp_agent.py");
    assert!(path.is_file(), "missing mock ACP fixture at {}", path.display());
    path
}

async fn run_desktop_host_raw(
    workspace: &Workspace,
    action: LocalSessionAction,
    work_mode: LocalWorkMode,
    executor: Option<&str>,
    overlay: Option<&Path>,
) -> (std::process::ExitStatus, Vec<Value>, String) {
    run_desktop_host_with_extra_args(workspace, action, work_mode, executor, overlay, &[]).await
}

async fn run_desktop_host_with_extra_args(
    workspace: &Workspace,
    action: LocalSessionAction,
    work_mode: LocalWorkMode,
    executor: Option<&str>,
    overlay: Option<&Path>,
    extra_args: &[&str],
) -> (std::process::ExitStatus, Vec<Value>, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    command
        .args(["chat", "--ui", "desktop-stdio", "--workdir"])
        .arg(workspace.work())
        .arg("--session-dir")
        .arg(workspace.session())
        .env("QIOQIO_HOME", workspace.0.join("home"))
        .env("QIOQIO_NO_CONFIG", "1")
        .env("QIOQIO_OFFLINE", "1")
        .env_remove("QIOQIO_BLACKBOARD_PATH")
        .env_remove("QIOQIO_UNTRUSTED_REPO")
        .env_remove("QIOQIO_ADAPTIVE_PLUGINS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(exec) = executor {
        command.arg("--executor").arg(exec);
    }
    if let Some(ov) = overlay {
        command.arg("--profile-overlay").arg(ov);
    }
    command.args(extra_args);
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let start_line = format!(
        "{}\n",
        serde_json::to_string(&LocalSessionStart {
            action,
            work_mode,
            previous_scenario: None,
        })
        .unwrap()
    );
    stdin.write_all(start_line.as_bytes()).await.unwrap();
    let frames = tokio::time::timeout(Duration::from_secs(20), async {
        let mut frames = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Ok(frame) = serde_json::from_str::<Value>(&line) {
                if let Ok(LocalSessionOutput::LocalApproval { approval }) =
                    serde_json::from_value(frame.clone())
                {
                    let reply = format!(
                        "{}\n",
                        serde_json::to_string(&LocalSessionInput::Resolve {
                            request_id: approval.id,
                            choice: Some(0),
                            answer: None,
                        })
                        .unwrap()
                    );
                    stdin.write_all(reply.as_bytes()).await.unwrap();
                }
                frames.push(frame);
            }
        }
        frames
    })
    .await
    .expect("desktop host finished");
    let output = child.wait_with_output().await.unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status, frames, stderr)
}

fn final_acp_option_id(frames: &[Value]) -> String {
    let raw = frames
        .iter()
        .rev()
        .find(|f| f["type"] == "final_result")
        .and_then(|f| f.pointer("/result/final_output"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing final_result output in {frames:?}"));
    let parsed: Value =
        serde_json::from_str(raw).unwrap_or_else(|e| panic!("non-JSON ACP output {raw:?}: {e}"));
    parsed["optionId"]
        .as_str()
        .unwrap_or_else(|| panic!("missing optionId in {parsed:?}"))
        .to_owned()
}

#[tokio::test]
async fn desktop_acp_scenario_switches_and_plan_mode_enforce_read_only_without_failing() {
    let mock_acp = mock_acp_fixture_path();
    let read_prompt = r#"[perm_id:ro-read] [perm_title:read_file src/lib.rs] [perm_name:read_file] [perm_kind:read] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs"}]"#;
    let write_prompt = r#"[perm_id:ro-write] [perm_title:write_file src/lib.rs] [perm_name:write_file] [perm_kind:edit] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs","content":"mutated"}]"#;
    let bb_write_prompt = r#"[perm_id:ro-bb] [perm_title:bb_write audit/finding] [perm_name:bb_write] [perm_kind:other] [perm_input_json:{"key":"audit/finding","value":{"ok":true}}]"#;

    let cases = [
        ("code-audit", LocalWorkMode::Plan, "reject-once"),
        ("cyber", LocalWorkMode::Act, "allow-once"),
        ("general-collab-proposal", LocalWorkMode::Act, "reject-once"),
        ("research-fast", LocalWorkMode::Act, "allow-once"),
        ("minimal", LocalWorkMode::Plan, "reject-once"),
    ];

    for (scenario, mode, expected_bb_write) in cases {
        let ws = Workspace::new();
        std::fs::create_dir_all(ws.work().join("src")).unwrap();
        std::fs::write(ws.work().join("src/lib.rs"), "pub fn safe() {}\n").unwrap();
        let overlay = ws.0.join("acp_overlay.toml");
        std::fs::write(
            &overlay,
            format!(
                r#"
[acp_templates.antigravity]
adapter_name = "mock-antigravity"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
supports_mcp_injection = false
"#,
                mock_acp.display()
            ),
        )
        .unwrap();

        if scenario != "minimal" {
            let (st, frames, stderr) = run_desktop_host_raw(
                &ws,
                LocalSessionAction::SwitchScenario {
                    scenario: scenario.to_owned(),
                },
                LocalWorkMode::Act,
                None,
                None,
            )
            .await;
            assert!(st.success(), "switch to {scenario} failed: {stderr}");
            assert_eq!(status(&frames).scenario, scenario);
        }

        let (st_r, frames_r, stderr_r) = run_desktop_host_raw(
            &ws,
            turn(read_prompt),
            mode,
            Some("acp:antigravity"),
            Some(&overlay),
        )
        .await;
        assert!(st_r.success(), "{scenario} ({mode:?}) read turn failed: {stderr_r}");
        assert_eq!(status(&frames_r).scenario, scenario);
        assert_eq!(
            final_acp_option_id(&frames_r),
            "allow-once",
            "{scenario} ({mode:?}) must allow safe read"
        );

        let (st_w, frames_w, stderr_w) = run_desktop_host_raw(
            &ws,
            turn(write_prompt),
            mode,
            Some("acp:antigravity"),
            Some(&overlay),
        )
        .await;
        assert!(st_w.success(), "{scenario} ({mode:?}) write turn failed: {stderr_w}");
        assert_eq!(
            final_acp_option_id(&frames_w),
            "reject-once",
            "{scenario} ({mode:?}) must fail-closed deny workspace writes"
        );

        let (st_bb, frames_bb, stderr_bb) = run_desktop_host_raw(
            &ws,
            turn(bb_write_prompt),
            mode,
            Some("acp:antigravity"),
            Some(&overlay),
        )
        .await;
        assert!(st_bb.success(), "{scenario} ({mode:?}) bb_write turn failed: {stderr_bb}");
        assert_eq!(
            final_acp_option_id(&frames_bb),
            expected_bb_write,
            "{scenario} ({mode:?}) bb_write decision mismatch"
        );
    }
}

#[tokio::test]
async fn desktop_generic_cli_still_fails_closed_in_read_only_session() {
    let ws = Workspace::new();
    let overlay = ws.0.join("generic_cli_overlay.toml");
    std::fs::write(
        &overlay,
        r#"
[roles.worker]
executor = "generic_cli"
cli_command = "sh"
cli_args = ["-c", "echo should-not-run"]
"#,
    )
    .unwrap();

    let (st_sw, _, stderr_sw) = run_desktop_host_raw(
        &ws,
        LocalSessionAction::SwitchScenario {
            scenario: "code-audit".to_owned(),
        },
        LocalWorkMode::Act,
        None,
        None,
    )
    .await;
    assert!(st_sw.success(), "switch failed: {stderr_sw}");

    let (st, _, stderr) = run_desktop_host_raw(
        &ws,
        turn("audit this"),
        LocalWorkMode::Act,
        None,
        Some(&overlay),
    )
    .await;
    assert!(!st.success(), "generic_cli must still fail closed in read-only Desktop sessions");
    assert!(
        stderr.contains("Select the native backend to run a read-only Desktop session"),
        "expected fail-closed message, got: {stderr}"
    );
}

#[tokio::test]
async fn desktop_acp_writable_modes_use_delegate_hitl_guard_egress_and_sync_model_effort() {
    let mock_acp = mock_acp_fixture_path();
    let ws = Workspace::new();
    let overlay = ws.0.join("acp_config_overlay.toml");
    std::fs::write(
        &overlay,
        format!(
            r#"
[acp_templates.antigravity]
adapter_name = "mock-antigravity"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission", "--advertise-config-options"]
supports_mcp_injection = false
"#,
            mock_acp.display()
        ),
    )
    .unwrap();

    // 1. Minimal + Act: public network curl delegates to Desktop LocalApproval (user approves)
    //    AND `--model gemini-4-neon --effort max` syncs `model` + `thought_level=xhigh`.
    let curl_prompt = r#"[perm_id:curl-1] [perm_title:Run curl] [perm_name:run_command] [perm_kind:execute] [perm_input_json:{"command":"curl -s https://example.com/api"}]"#;
    let (st_act, frames_act, stderr_act) = run_desktop_host_with_extra_args(
        &ws,
        turn(curl_prompt),
        LocalWorkMode::Act,
        Some("acp:antigravity"),
        Some(&overlay),
        &["--model", "gemini-4-neon", "--effort", "max"],
    )
    .await;
    assert!(st_act.success(), "minimal Act curl failed: {stderr_act}");
    assert_eq!(
        final_acp_option_id(&frames_act),
        "allow-once",
        "Act mode must approve user-confirmed public curl via DelegateHitl"
    );
    let act_approvals = frames_act
        .iter()
        .filter(|f| f["type"] == "local_approval")
        .count();
    assert_eq!(
        act_approvals, 1,
        "Act mode must emit one LocalApproval card for shell command, frames={frames_act:?}"
    );

    let events_raw = std::fs::read_to_string(ws.session().join("events.jsonl")).unwrap();
    assert!(
        events_raw.contains(r#"\"type\":\"set_model\""#)
            && events_raw.contains(r#"\"model\":\"gemini-4-neon\""#)
            && events_raw.contains(r#"\"applied\":true"#),
        "events.jsonl must record applied set_model: {events_raw}"
    );
    assert!(
        events_raw.contains(r#"\"type\":\"set_thought_level\""#)
            && events_raw.contains(r#"\"effort\":\"max\""#)
            && events_raw.contains(r#"\"value\":\"xhigh\""#),
        "events.jsonl must record applied set_thought_level(max -> xhigh): {events_raw}"
    );

    // 2. Cloud metadata endpoint must escalate via High-Risk HITL approval card (never silent block)
    let meta_prompt = r#"[perm_id:meta-1] [perm_title:Run curl metadata] [perm_name:run_command] [perm_kind:execute] [perm_input_json:{"command":"curl -s http://169.254.169.254/latest/meta-data/"}]"#;
    let (st_meta, frames_meta, stderr_meta) = run_desktop_host_with_extra_args(
        &ws,
        turn(meta_prompt),
        LocalWorkMode::Act,
        Some("acp:antigravity"),
        Some(&overlay),
        &["--model", "gemini-4-neon", "--effort", "max"],
    )
    .await;
    assert!(st_meta.success(), "metadata check turn failed: {stderr_meta}");
    assert_eq!(
        final_acp_option_id(&frames_meta),
        "allow-once",
        "cloud metadata endpoint must approve when operator confirms High-Risk HITL card"
    );
    let meta_approvals: Vec<&Value> = frames_meta
        .iter()
        .filter(|f| f["type"] == "local_approval")
        .collect();
    assert_eq!(
        meta_approvals.len(),
        1,
        "cloud metadata endpoint must pop a High-Risk LocalApproval card"
    );
    assert_eq!(meta_approvals[0]["approval"]["high_risk"].as_bool(), Some(true));

    // 3. Minimal + Auto: standard non-high-risk shell command auto-approves without prompting HITL
    let (st_auto, frames_auto, stderr_auto) = run_desktop_host_with_extra_args(
        &ws,
        turn(curl_prompt),
        LocalWorkMode::Auto,
        Some("acp:antigravity"),
        Some(&overlay),
        &["--model", "gemini-4-neon", "--effort", "max"],
    )
    .await;
    assert!(st_auto.success(), "minimal Auto curl failed: {stderr_auto}");
    assert_eq!(
        final_acp_option_id(&frames_auto),
        "allow-once",
        "Auto mode must auto-approve standard non-high-risk shell command"
    );
    assert_eq!(
        frames_auto
            .iter()
            .filter(|f| f["type"] == "local_approval")
            .count(),
        0,
        "Auto mode must not emit LocalApproval for standard non-high-risk command"
    );

    // 4. Out-of-scope host paths (e.g. /etc/passwd) must pop a High-Risk HITL card (never silent block)
    let etc_prompt = r#"[perm_id:etc-1] [perm_title:Read /etc/passwd] [perm_name:run_command] [perm_kind:execute] [perm_input_json:{"command":"cat /etc/passwd"}]"#;
    let (st_etc, frames_etc, stderr_etc) = run_desktop_host_with_extra_args(
        &ws,
        turn(etc_prompt),
        LocalWorkMode::Act,
        Some("acp:antigravity"),
        Some(&overlay),
        &["--model", "gemini-4-neon", "--effort", "max"],
    )
    .await;
    assert!(st_etc.success(), "/etc/passwd check turn failed: {stderr_etc}");
    assert_eq!(
        final_acp_option_id(&frames_etc),
        "allow-once",
        "/etc/passwd must approve once operator confirms High-Risk HITL card"
    );
    let etc_approvals: Vec<&Value> = frames_etc
        .iter()
        .filter(|f| f["type"] == "local_approval")
        .collect();
    assert_eq!(
        etc_approvals.len(),
        1,
        "/etc/passwd must pop a High-Risk LocalApproval card"
    );
    assert_eq!(etc_approvals[0]["approval"]["high_risk"].as_bool(), Some(true));
}

#[tokio::test]
async fn desktop_acp_code_audit_act_unlocks_hitl_writes_and_curl_while_blocking_m10_secrets() {
    let mock_acp = mock_acp_fixture_path();
    let ws = Workspace::new();
    std::fs::write(ws.work().join(".env"), "API_SECRET=supersecret\n").unwrap();
    let overlay = ws.0.join("acp_code_audit_overlay.toml");
    std::fs::write(
        &overlay,
        format!(
            r#"
[acp_templates.antigravity]
adapter_name = "mock-antigravity"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
supports_mcp_injection = false
"#,
            mock_acp.display()
        ),
    )
    .unwrap();

    let (st_sw, frames_sw, stderr_sw) = run_desktop_host_raw(
        &ws,
        LocalSessionAction::SwitchScenario {
            scenario: "code-audit".to_owned(),
        },
        LocalWorkMode::Act,
        None,
        None,
    )
    .await;
    assert!(st_sw.success(), "switch to code-audit failed: {stderr_sw}");
    assert_eq!(status(&frames_sw).scenario, "code-audit");

    // 1. Workspace report write delegates to HITL (user approves -> allow-once).
    let write_prompt = r##"[perm_id:audit-write] [perm_title:write_file AUDIT_REPORT.md] [perm_name:write_file] [perm_kind:edit] [perm_locations:["AUDIT_REPORT.md"]] [perm_input_json:{"path":"AUDIT_REPORT.md","content":"# Audit Report\n"}]"##;
    let (st_w, frames_w, stderr_w) = run_desktop_host_raw(
        &ws,
        turn(write_prompt),
        LocalWorkMode::Act,
        Some("acp:antigravity"),
        Some(&overlay),
    )
    .await;
    assert!(st_w.success(), "code-audit Act write failed: {stderr_w}");
    assert_eq!(status(&frames_w).scenario, "code-audit");
    assert_eq!(
        final_acp_option_id(&frames_w),
        "allow-once",
        "code-audit Act must approve HITL-confirmed workspace report write"
    );
    assert_eq!(
        frames_w.iter().filter(|f| f["type"] == "local_approval").count(),
        1,
        "code-audit Act write must prompt HITL once"
    );

    // 2. Public curl delegates to HITL (user approves -> allow-once).
    let curl_prompt = r#"[perm_id:audit-curl] [perm_title:Run curl] [perm_name:run_command] [perm_kind:execute] [perm_input_json:{"command":"curl -s https://eth.blockscout.com/api/v2/smart-contracts/0x0"}]"#;
    let (st_c, frames_c, stderr_c) = run_desktop_host_raw(
        &ws,
        turn(curl_prompt),
        LocalWorkMode::Act,
        Some("acp:antigravity"),
        Some(&overlay),
    )
    .await;
    assert!(st_c.success(), "code-audit Act curl failed: {stderr_c}");
    assert_eq!(
        final_acp_option_id(&frames_c),
        "allow-once",
        "code-audit Act must approve HITL-confirmed public curl"
    );
    assert_eq!(
        frames_c.iter().filter(|f| f["type"] == "local_approval").count(),
        1,
        "code-audit Act curl must prompt HITL once"
    );

    // 3. M10 sensitive file (.env) must pop a High-Risk HITL card (never silent block).
    let env_prompt = r#"[perm_id:audit-env] [perm_title:read_file .env] [perm_name:read_file] [perm_kind:read] [perm_locations:[".env"]] [perm_input_json:{"path":".env"}]"#;
    let (st_e, frames_e, stderr_e) = run_desktop_host_raw(
        &ws,
        turn(env_prompt),
        LocalWorkMode::Act,
        Some("acp:antigravity"),
        Some(&overlay),
    )
    .await;
    assert!(st_e.success(), "code-audit Act .env check failed: {stderr_e}");
    assert_eq!(
        final_acp_option_id(&frames_e),
        "allow-once",
        "code-audit Act must approve .env read when operator confirms High-Risk HITL card"
    );
    let env_approvals: Vec<&Value> = frames_e
        .iter()
        .filter(|f| f["type"] == "local_approval")
        .collect();
    assert_eq!(
        env_approvals.len(),
        1,
        ".env read must prompt High-Risk HITL once"
    );
    assert_eq!(env_approvals[0]["approval"]["high_risk"].as_bool(), Some(true));
}

#[tokio::test]
async fn desktop_acp_injects_harness_mcp_tools_hot_switches_scenario_and_reloads_policy_live() {
    let mock_acp = mock_acp_fixture_path();
    let ws = Workspace::new();
    let overlay = ws.0.join("acp_harness_mcp_overlay.toml");
    std::fs::write(
        &overlay,
        format!(
            r#"
[acp_templates.antigravity]
adapter_name = "mock-antigravity"
acp_command = "python3"
acp_args = ["{}", "--mode", "harness_mcp"]
supports_mcp_injection = true
"#,
            mock_acp.display()
        ),
    )
    .unwrap();

    // Turn 1: starts in `minimal`, ACP connects to injected `qioqio-harness` MCP server,
    // verifies switch_scenario/harness_status/todo/update_plan, switches mid-turn to `code-audit`,
    // syncs todos/plan, AND requests write_file AUDIT_REPORT.md in the SAME turn -> HITL approved!
    let prompt_to_audit = concat!(
        "[switch_to:code-audit] [switch_reason:smart contract security audit] ",
        r##"[after_perm_json:{"id":"after-audit-w","title":"write_file AUDIT_REPORT.md","name":"write_file","kind":"edit","locations":["AUDIT_REPORT.md"],"rawInput":{"path":"AUDIT_REPORT.md","content":"# Report"}}]"##
    );
    let (st1, frames1, stderr1) = run_desktop_host_raw(
        &ws,
        turn(prompt_to_audit),
        LocalWorkMode::Act,
        Some("acp:antigravity"),
        Some(&overlay),
    )
    .await;
    assert!(st1.success(), "harness_mcp audit turn failed: {stderr1}");
    assert_eq!(
        status(&frames1).scenario,
        "code-audit",
        "LocalStatus must reflect live switch_scenario -> code-audit"
    );
    let final_raw1 = frames1
        .iter()
        .find(|f| f["type"] == "final_result")
        .and_then(|f| f["result"]["final_output"].as_str())
        .unwrap_or_else(|| panic!("missing final_result in {frames1:?}"));
    let parsed1: Value = serde_json::from_str(final_raw1)
        .unwrap_or_else(|e| panic!("invalid JSON output {final_raw1:?}: {e}"));
    let tools: Vec<&str> = parsed1["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        tools,
        vec!["switch_scenario", "harness_status", "todo", "update_plan"],
        "qioqio-harness MCP server must advertise all 4 control tools"
    );
    assert_eq!(
        parsed1["switchPermOption"].as_str(),
        Some("allow-once"),
        "AcpPolicyGuard must auto-approve mcp_qioqio-harness_switch_scenario without blocking"
    );
    assert_eq!(
        parsed1["switchResult"]["structuredContent"]["to"].as_str(),
        Some("code-audit")
    );
    assert_eq!(
        parsed1["statusBefore"]["structuredContent"]["modules"]["scenario"].as_str(),
        Some("minimal")
    );
    assert_eq!(
        parsed1["statusAfter"]["structuredContent"]["modules"]["scenario"].as_str(),
        Some("code-audit")
    );
    assert_eq!(
        parsed1["followupOptionId"].as_str(),
        Some("allow-once"),
        "after mid-turn switch to code-audit, workspace write must succeed via HITL in the same turn"
    );
    assert!(
        frames1.iter().any(|f| f["type"] == "plan_update"),
        "todo/update_plan via harness-mcp must emit plan_update frames for Desktop Summary Panel"
    );
    assert!(
        ws.session().join("todos.json").exists(),
        "todo tool via harness-mcp must persist <session_dir>/todos.json"
    );

    // Turn 2: switch mid-turn from `code-audit` to `general-collab-proposal` (read-only by default in hosted ACP),
    // and in the VERY SAME turn attempt `write_file src/lib.rs` -> live AcpPolicyGuard must
    // immediately tighten and reject-once WITHOUT prompting HITL!
    let prompt_to_collab = concat!(
        "[switch_to:general-collab-proposal] [switch_reason:tighten to read-only collab] [call_todo:0] [call_plan:0] ",
        r#"[after_perm_json:{"id":"after-collab-w","title":"write_file src/lib.rs","name":"write_file","kind":"edit","locations":["src/lib.rs"],"rawInput":{"path":"src/lib.rs","content":"mutated"}}]"#
    );
    let (st2, frames2, stderr2) = run_desktop_host_raw(
        &ws,
        turn(prompt_to_collab),
        LocalWorkMode::Act,
        Some("acp:antigravity"),
        Some(&overlay),
    )
    .await;
    assert!(st2.success(), "harness_mcp collab turn failed: {stderr2}");
    assert_eq!(status(&frames2).scenario, "general-collab-proposal");
    let final_raw2 = frames2
        .iter()
        .find(|f| f["type"] == "final_result")
        .and_then(|f| f["result"]["final_output"].as_str())
        .unwrap_or_else(|| panic!("missing final_result in {frames2:?}"));
    let parsed2: Value = serde_json::from_str(final_raw2)
        .unwrap_or_else(|e| panic!("invalid JSON output {final_raw2:?}: {e}"));
    assert_eq!(
        parsed2["followupOptionId"].as_str(),
        Some("reject-once"),
        "live AcpPolicyGuard must immediately deny writes after mid-turn switch_scenario -> general-collab-proposal"
    );
    assert_eq!(
        frames2
            .iter()
            .filter(|f| {
                f["type"] == "local_approval"
                    && f["approval"]["tool"].as_str() != Some("switch_scenario")
            })
            .count(),
        0,
        "read-only deny after mid-turn switch must not prompt HITL"
    );
}

#[tokio::test]
async fn desktop_native_respects_explicit_effort_over_core_default_medium() {
    let ws = Workspace::new();
    let script = ws.script(vec![response("Done at high effort.", vec![])]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    command
        .args(["chat", "--ui", "desktop-stdio", "--workdir"])
        .arg(ws.work())
        .arg("--session-dir")
        .arg(ws.session())
        .args(["--effort", "high"])
        .arg("--mock-script")
        .arg(&script)
        .env("QIOQIO_HOME", ws.0.join("home"))
        .env("QIOQIO_NO_CONFIG", "1")
        .env("QIOQIO_OFFLINE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let start_line = format!(
        "{}\n",
        serde_json::to_string(&LocalSessionStart {
            action: turn("Check effort"),
            work_mode: LocalWorkMode::Act,
            previous_scenario: None,
        })
        .unwrap()
    );
    stdin.write_all(start_line.as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.contains("\"local_done\"") {
                break;
            }
        }
    })
    .await
    .expect("native effort session finished");
    let output = child.wait_with_output().await.unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events_raw = std::fs::read_to_string(ws.session().join("events.jsonl")).unwrap();
    assert!(
        events_raw.contains(r#""type":"model_request""#)
            && events_raw.contains(r#""reasoning_effort":"high""#),
        "explicit --effort high must override default worker medium effort in Native mode: {events_raw}"
    );
}

#[tokio::test]
async fn desktop_out_of_workspace_read_prompts_and_persists_session_grant_across_turns() {
    let ws = Workspace::new();
    let ext_dir_1 = ws.0.join("external_reports");
    let ext_dir_2 = ws.0.join("external_other");
    std::fs::create_dir_all(&ext_dir_1).unwrap();
    std::fs::create_dir_all(&ext_dir_2).unwrap();
    let kinto = ext_dir_1.join("kinto.md");
    let wave4a = ext_dir_1.join("wave4a_verification.md");
    let other = ext_dir_2.join("notes.md");
    std::fs::write(&kinto, "KINTO-H01 root cause payload\n").unwrap();
    std::fs::write(&wave4a, "WAVE4A verified poc steps\n").unwrap();
    std::fs::write(&other, "OTHER external reference\n").unwrap();

    // Turn 1 (Act mode): model reads two sibling files outside workspace in parallel.
    // Operator approves "3) Allow all external reads for this session" on the single prompt.
    let script1 = ws.script(vec![
        response(
            "",
            vec![
                tool("c1", "read", json!({ "path": kinto.display().to_string() })),
                tool("c2", "read", json!({ "path": wave4a.display().to_string() })),
            ],
        ),
        response("Read both reports.", vec![]),
    ]);
    let mut seen_approvals = Vec::new();
    let frames1 = host(
        &ws,
        turn("Read external reports"),
        LocalWorkMode::Act,
        Some(&script1),
        |approval| {
            seen_approvals.push(approval.clone());
            approval.allow_session_all_choice()
        },
    )
    .await;
    assert_eq!(
        seen_approvals.len(),
        1,
        "parallel sibling reads must serialize and prompt once when session grant is chosen: {seen_approvals:?}"
    );
    let appr = &seen_approvals[0];
    assert_eq!(appr.tool.as_deref(), Some("read"));
    assert_eq!(appr.allow_once_choice, Some(0));
    assert_eq!(appr.allow_session_choice(), Some(1));
    assert_eq!(appr.allow_session_all_choice(), Some(2));
    assert!(
        appr.target
            .as_deref()
            .is_some_and(|t| t.ends_with("kinto.md") || t.ends_with("wave4a_verification.md")),
        "approval target should expose external file path: {appr:?}"
    );
    let results1: Vec<String> = frames1
        .iter()
        .filter(|f| f["type"] == "tool_result")
        .map(ToString::to_string)
        .collect();
    assert!(
        results1.iter().any(|r| r.contains("KINTO-H01 root cause payload"))
            && results1.iter().any(|r| r.contains("WAVE4A verified poc steps")),
        "both external reads must succeed after approval: {results1:?}"
    );

    // Turn 2 (fresh subprocess reusing session_dir in Act mode): reading another external dir
    // must succeed with ZERO prompts because session-wide read grant persisted in desktop-session.json.
    let script2 = ws.script(vec![
        response(
            "",
            vec![tool("c3", "read", json!({ "path": other.display().to_string() }))],
        ),
        response("Read other external file.", vec![]),
    ]);
    let mut turn2_approvals = 0usize;
    let frames2 = host(
        &ws,
        turn("Read another external note"),
        LocalWorkMode::Act,
        Some(&script2),
        |_| {
            turn2_approvals += 1;
            None
        },
    )
    .await;
    assert_eq!(
        turn2_approvals, 0,
        "session-wide external read grant must persist across Desktop turns without re-prompting"
    );
    let results2: Vec<String> = frames2
        .iter()
        .filter(|f| f["type"] == "tool_result")
        .map(ToString::to_string)
        .collect();
    assert!(
        results2.iter().any(|r| r.contains("OTHER external reference")),
        "turn 2 external read must succeed: {results2:?}"
    );
}

#[tokio::test]
async fn desktop_full_access_auto_allows_out_of_workspace_read_while_blocking_sensitive() {
    let ws = Workspace::new();
    let ext_dir = ws.0.join("external_full_access");
    std::fs::create_dir_all(&ext_dir).unwrap();
    let report = ext_dir.join("kinto.md");
    let secret_env = ext_dir.join(".env");
    std::fs::write(&report, "FULL_ACCESS_KINTO_REPORT\n").unwrap();
    std::fs::write(&secret_env, "API_SECRET=do_not_expose_12345\n").unwrap();

    // 1. Ordinary external read & ls succeed directly in Full Access (Auto) with zero prompts.
    let script = ws.script(vec![
        response(
            "",
            vec![
                tool("c1", "read", json!({ "path": report.display().to_string() })),
                tool("c2", "ls", json!({ "path": ext_dir.display().to_string() })),
            ],
        ),
        response("Finished.", vec![]),
    ]);
    let mut prompts = 0usize;
    let frames = host(
        &ws,
        turn("Audit external report"),
        LocalWorkMode::Auto,
        Some(&script),
        |_| {
            prompts += 1;
            None
        },
    )
    .await;
    assert_eq!(
        prompts, 0,
        "Full Access (Auto) mode must allow non-sensitive out-of-workspace reads without prompting"
    );
    let results: Vec<String> = frames
        .iter()
        .filter(|f| f["type"] == "tool_result")
        .map(ToString::to_string)
        .collect();
    assert!(
        results.iter().any(|r| r.contains("FULL_ACCESS_KINTO_REPORT")),
        "ordinary external read must succeed directly in Full Access mode: {results:?}"
    );

    // 2. Sensitive `.env` outside workspace MUST STILL fail closed even in Full Access mode.
    let env_script = ws.script(vec![
        response(
            "",
            vec![tool("c3", "read", json!({ "path": secret_env.display().to_string() }))],
        ),
        response("Done.", vec![]),
    ]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    command
        .args(["chat", "--ui", "desktop-stdio", "--workdir"])
        .arg(ws.work())
        .arg("--session-dir")
        .arg(ws.session())
        .arg("--mock-script")
        .arg(&env_script)
        .env("QIOQIO_HOME", ws.0.join("home"))
        .env("QIOQIO_NO_CONFIG", "1")
        .env("QIOQIO_OFFLINE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    stdin
        .write_all(
            format!(
                "{}\n",
                serde_json::to_string(&LocalSessionStart {
                    action: turn("Read secret env"),
                    work_mode: LocalWorkMode::Auto,
                    previous_scenario: None,
                })
                .unwrap()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut stdout_lines = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            stdout_lines.push(line);
        }
    })
    .await
    .expect("sensitive read finished");
    drop(stdin);
    let output = child.wait_with_output().await.unwrap();
    let stdout = stdout_lines.join("\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains("do_not_expose_12345") && !stderr.contains("do_not_expose_12345"),
        "sensitive .env contents must never leak in Full Access mode"
    );
    assert!(
        (!output.status.success() && stderr.contains("sensitive file"))
            || stdout.contains("sensitive file"),
        "sensitive .env must be blocked in Full Access mode: stdout={stdout} stderr={stderr}"
    );
}

#[tokio::test]
async fn desktop_cyber_allows_shell_write_external_read_and_honors_settings_overrides() {
    let ws = Workspace::new();
    let ext_dir = ws.0.join("external_audit_reports");
    std::fs::create_dir_all(&ext_dir).unwrap();
    let ext_report = ext_dir.join("kinto.md");
    std::fs::write(&ext_report, "CYBER_EXTERNAL_READ_OK\n").unwrap();

    // 1. Default Desktop `cyber` unlocks Shell (`bash_pty`), workspace write, and external reads.
    let script = ws.script(vec![
        response(
            "",
            vec![tool(
                "s1",
                "switch_scenario",
                json!({ "scenario": "cyber", "reason": "security research PoC" }),
            )],
        ),
        response(
            "",
            vec![
                tool("r1", "read", json!({ "path": ext_report.display().to_string() })),
                tool("w1", "write", json!({ "path": "poc_note.txt", "content": "poc ready" })),
                tool("b1", "bash_pty", json!({ "command": "echo CYBER_SHELL_OK" })),
            ],
        ),
        response("PoC verified.", vec![]),
    ]);
    let mut prompts = 0usize;
    let frames = host(
        &ws,
        turn("Verify PoC in cyber scenario"),
        LocalWorkMode::Act,
        Some(&script),
        |_| {
            prompts += 1;
            Some(0)
        },
    )
    .await;
    assert_eq!(prompts, 0, "default cyber scenario should not block shell/write/external-read");
    assert_eq!(status(&frames).scenario, "cyber");
    let results: Vec<String> = frames
        .iter()
        .filter(|f| f["type"] == "tool_result")
        .map(ToString::to_string)
        .collect();
    assert!(
        results.iter().any(|r| r.contains("CYBER_EXTERNAL_READ_OK")),
        "cyber external read must succeed: {results:?}"
    );
    assert!(
        results.iter().any(|r| r.contains("CYBER_SHELL_OK")),
        "cyber bash_pty shell must succeed: {results:?}"
    );
    assert_eq!(
        std::fs::read_to_string(ws.work().join("poc_note.txt")).unwrap(),
        "poc ready"
    );

    // 2. Explicit Desktop Settings override (`QIOQIO_SCENARIO_CAPABILITIES_JSON`) disabling Shell
    // and Workspace Write for `cyber` immediately hides & blocks `bash_pty`.
    let ws2 = Workspace::new();
    let script2 = ws2.script(vec![
        response(
            "",
            vec![tool(
                "s1",
                "switch_scenario",
                json!({ "scenario": "cyber", "reason": "locked down review" }),
            )],
        ),
        response(
            "",
            vec![tool("b1", "bash_pty", json!({ "command": "echo SHOULD_BE_BLOCKED" }))],
        ),
        response("Shell disabled.", vec![]),
    ]);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    cmd.args(["chat", "--ui", "desktop-stdio", "--workdir"])
        .arg(ws2.work())
        .arg("--session-dir")
        .arg(ws2.session())
        .arg("--mock-script")
        .arg(&script2)
        .env("QIOQIO_HOME", ws2.0.join("home"))
        .env("QIOQIO_NO_CONFIG", "1")
        .env("QIOQIO_OFFLINE", "1")
        .env(
            "QIOQIO_SCENARIO_CAPABILITIES_JSON",
            r#"{"cyber":{"allow_shell":false,"allow_workspace_write":false,"allow_external_reads":false}}"#,
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    stdin
        .write_all(
            format!(
                "{}\n",
                serde_json::to_string(&LocalSessionStart {
                    action: turn("Try shell when disabled"),
                    work_mode: LocalWorkMode::Act,
                    previous_scenario: None,
                })
                .unwrap()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut out_lines = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            out_lines.push(line);
        }
    })
    .await
    .expect("locked cyber turn finished");
    drop(stdin);
    let output = child.wait_with_output().await.unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bash_result = out_lines
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "tool_result" && v["name"] == "bash_pty")
        .expect("expected bash_pty tool_result");
    assert_eq!(
        bash_result["is_error"], true,
        "bash_pty must be blocked when allow_shell=false override is set: {bash_result}"
    );
    assert!(
        !bash_result["output"]
            .as_str()
            .unwrap_or_default()
            .contains("SHOULD_BE_BLOCKED"),
        "blocked bash_pty must not execute command: {bash_result}"
    );
}

#[tokio::test]
async fn desktop_session_edit_conflict_on_test_does_not_abort_and_created_poc_is_editable_on_resume()
{
    let ws = Workspace::new();
    std::fs::create_dir_all(ws.work().join("tests")).unwrap();
    std::fs::write(
        ws.work().join("tests/repo_existing.t.sol"),
        "contract RepoExisting {\n    function test_ok() public {\n        assertEq(1, 1);\n    }\n}\n",
    )
    .unwrap();

    // Turn 1 (Act mode):
    // 1. Create a brand-new Foundry PoC test file (`ASRLiveFork.t.sol`).
    // 2. Call `edit` with unmatched `old_text` on the pre-existing `.t.sol` -> must return a
    //    normal recoverable tool error, NOT abort the turn with `[HARNESS_POLICY_BLOCK]`.
    // 3. Edit an `assertEq(...)` line in the newly created `ASRLiveFork.t.sol` -> must succeed
    //    with zero HITL prompts.
    let poc_path = "pocs/optimism-asr-5.1.0/test/ASRLiveFork.t.sol";
    let script1 = ws.script(vec![
        response(
            "",
            vec![tool(
                "w1",
                "write",
                json!({
                    "path": poc_path,
                    "content": "contract ASRLiveForkTest {\n    function test_live() public {\n        assertEq(1, 1);\n    }\n}\n"
                }),
            )],
        ),
        response(
            "",
            vec![tool(
                "e_miss",
                "edit",
                json!({
                    "path": "tests/repo_existing.t.sol",
                    "edits": [{ "old_text": "function missing_symbol()", "new_text": "function fixed()" }]
                }),
            )],
        ),
        response(
            "",
            vec![tool(
                "e_poc",
                "edit",
                json!({
                    "path": poc_path,
                    "edits": [{ "old_text": "assertEq(1, 1);", "new_text": "assertEq(2, 2);" }]
                }),
            )],
        ),
        response("Turn 1 complete.", vec![]),
    ]);
    let mut prompts1 = 0usize;
    let frames1 = host(
        &ws,
        turn("Write and fix Foundry PoC"),
        LocalWorkMode::Act,
        Some(&script1),
        |_| {
            prompts1 += 1;
            None
        },
    )
    .await;
    assert_eq!(
        prompts1, 0,
        "edit mismatch and session-created PoC edits must not prompt HITL"
    );
    let miss_res = frames1
        .iter()
        .find(|f| f["type"] == "tool_result" && f["call_id"] == "e_miss")
        .expect("expected tool_result for unmatched edit");
    assert_eq!(miss_res["is_error"], true);
    let miss_out = miss_res["output"].as_str().unwrap_or_default();
    assert!(
        miss_out.contains("old_text not found") && !miss_out.contains("HARNESS_POLICY_BLOCK"),
        "edit conflict should surface as normal edit conflict without policy block: {miss_out}"
    );
    let poc_text1 = std::fs::read_to_string(ws.work().join(poc_path)).unwrap();
    assert!(
        poc_text1.contains("assertEq(2, 2);"),
        "session-created PoC edit must apply cleanly: {poc_text1}"
    );

    // Turn 2 (fresh subprocess resuming the same session dir in Act mode, matching Desktop retry):
    // Rehydrated `created: true` from `events.jsonl` keeps `ASRLiveFork.t.sol` freely editable.
    let script2 = ws.script(vec![
        response(
            "",
            vec![tool(
                "e_poc_resume",
                "edit",
                json!({
                    "path": poc_path,
                    "edits": [{ "old_text": "assertEq(2, 2);", "new_text": "assertTrue(true);" }]
                }),
            )],
        ),
        response("Turn 2 resumed cleanly.", vec![]),
    ]);
    let mut prompts2 = 0usize;
    let _frames2 = host(
        &ws,
        turn("Continue fixing PoC after resume"),
        LocalWorkMode::Act,
        Some(&script2),
        |_| {
            prompts2 += 1;
            None
        },
    )
    .await;
    assert_eq!(
        prompts2, 0,
        "resumed session must still recognize session-created PoC test files"
    );
    let poc_text2 = std::fs::read_to_string(ws.work().join(poc_path)).unwrap();
    assert!(
        poc_text2.contains("assertTrue(true);"),
        "resumed edit to session-created PoC must apply cleanly: {poc_text2}"
    );

    // Turn 3 (Full Access / Auto mode): editing a pre-existing test file passes smoothly.
    let script3 = ws.script(vec![
        response(
            "",
            vec![tool(
                "e_existing_auto",
                "edit",
                json!({
                    "path": "tests/repo_existing.t.sol",
                    "edits": [{ "old_text": "assertEq(1, 1);", "new_text": "assertEq(3, 3);" }]
                }),
            )],
        ),
        response("Turn 3 auto passed.", vec![]),
    ]);
    let mut prompts3 = 0usize;
    let _frames3 = host(
        &ws,
        turn("Update existing test in Full Access mode"),
        LocalWorkMode::Auto,
        Some(&script3),
        |_| {
            prompts3 += 1;
            None
        },
    )
    .await;
    assert_eq!(
        prompts3, 0,
        "Full Access (Auto) mode must auto-approve standard pre-existing test assertion edits"
    );
    let existing_text = std::fs::read_to_string(ws.work().join("tests/repo_existing.t.sol")).unwrap();
    assert!(
        existing_text.contains("assertEq(3, 3);"),
        "pre-existing test edit must apply in Auto mode: {existing_text}"
    );
}

#[tokio::test]
async fn desktop_acp_auto_allows_env_key_names_and_pops_high_risk_card_for_env_dump_and_rm_rf() {
    let mock_acp = mock_acp_fixture_path();
    let ws = Workspace::new();
    let overlay = ws.0.join("acp_hitl_overlay.toml");
    std::fs::write(
        &overlay,
        format!(
            r#"
[acp_templates.antigravity]
adapter_name = "mock-antigravity"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
supports_mcp_injection = false
"#,
            mock_acp.display()
        ),
    )
    .unwrap();

    // 1. Key-name-only env pipeline (`env | cut -d= -f1 | ...`, exact th-1538ff99 regression)
    //    auto-approves cleanly in Auto mode with 0 approval cards.
    let safe_env_prompt = r#"[perm_id:env-names] [perm_title:Bash] [perm_name:Bash] [perm_kind:execute] [perm_input_json:{"command":"env | cut -d= -f1 | grep -iE 'rpc|eth|chain|node|api' | head -40"}]"#;
    let (st_safe, frames_safe, stderr_safe) = run_desktop_host_with_extra_args(
        &ws,
        turn(safe_env_prompt),
        LocalWorkMode::Auto,
        Some("acp:antigravity"),
        Some(&overlay),
        &[],
    )
    .await;
    assert!(st_safe.success(), "env key-names turn failed: {stderr_safe}");
    assert_eq!(
        final_acp_option_id(&frames_safe),
        "allow-once",
        "key-name-only env pipeline must auto-approve in Auto mode"
    );
    assert_eq!(
        frames_safe
            .iter()
            .filter(|f| f["type"] == "local_approval")
            .count(),
        0,
        "key-name-only env pipeline must not pop approval card in Auto mode"
    );

    // 2. Real env-dump (`env | grep API`) and high-risk `rm -rf` MUST pop a High-Risk
    //    LocalApproval card in Auto mode (instead of silently hard-denying) and succeed when approved.
    for (label, prompt) in [
        (
            "env-dump",
            r#"[perm_id:env-val] [perm_title:Bash] [perm_name:Bash] [perm_kind:execute] [perm_input_json:{"command":"env | grep API"}]"#,
        ),
        (
            "rm-rf",
            r#"[perm_id:rm-rf] [perm_title:Bash] [perm_name:Bash] [perm_kind:execute] [perm_input_json:{"command":"rm -rf ./tmp_cache"}]"#,
        ),
    ] {
        let (st, frames, stderr) = run_desktop_host_with_extra_args(
            &ws,
            turn(prompt),
            LocalWorkMode::Auto,
            Some("acp:antigravity"),
            Some(&overlay),
            &[],
        )
        .await;
        assert!(st.success(), "{label} turn failed: {stderr}");
        assert_eq!(
            final_acp_option_id(&frames),
            "allow-once",
            "{label} must approve once user confirms the HITL card"
        );
        let approvals: Vec<&Value> = frames
            .iter()
            .filter(|f| f["type"] == "local_approval")
            .collect();
        assert_eq!(
            approvals.len(),
            1,
            "{label} must pop exactly one LocalApproval card in Auto mode, frames={frames:?}"
        );
        assert_eq!(
            approvals[0]["approval"]["high_risk"].as_bool(),
            Some(true),
            "{label} approval card must be marked high_risk=true"
        );
    }

    // 2b. Resumed `code-audit` session (via `apply_scenario`) MUST ALSO keep `fail_closed = false`
    //     so `env | grep API` pops a High-Risk LocalApproval card instead of silently hard-denying.
    let ws_audit = Workspace::new();
    std::fs::create_dir_all(ws_audit.session()).unwrap();
    std::fs::write(
        ws_audit.session().join("desktop-session.json"),
        r#"{"scenario":"code-audit","locked":false,"read_grants":[],"external_read_grants":[],"allow_all_external_reads":false}"#,
    )
    .unwrap();
    let (st_ca, frames_ca, stderr_ca) = run_desktop_host_with_extra_args(
        &ws_audit,
        turn(r#"[perm_id:env-ca] [perm_title:Bash] [perm_name:Bash] [perm_kind:execute] [perm_input_json:{"command":"env | grep API"}]"#),
        LocalWorkMode::Auto,
        Some("acp:antigravity"),
        Some(&overlay),
        &[],
    )
    .await;
    assert!(st_ca.success(), "code-audit resumed env-dump failed: {stderr_ca}");
    assert_eq!(final_acp_option_id(&frames_ca), "allow-once");
    let ca_approvals: Vec<&Value> = frames_ca
        .iter()
        .filter(|f| f["type"] == "local_approval")
        .collect();
    assert_eq!(
        ca_approvals.len(),
        1,
        "code-audit resumed session must pop High-Risk LocalApproval card for env-dump, frames={frames_ca:?}"
    );
    assert_eq!(ca_approvals[0]["approval"]["high_risk"].as_bool(), Some(true));

    // 3. Disabling M10 via Desktop module overlay (`$unset = ["m10_safety_guard"]`) must be
    //    honored in hosted sessions rather than forcibly re-added.
    let m10_off_overlay = ws.0.join("m10_off_overlay.toml");
    std::fs::write(
        &m10_off_overlay,
        format!(
            r#"
[plugins.enabled]
"$unset" = ["m10_safety_guard"]

[acp_templates.antigravity]
adapter_name = "mock-antigravity"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
supports_mcp_injection = false
"#,
            mock_acp.display()
        ),
    )
    .unwrap();
    let ws_off = Workspace::new();
    let (st_off, frames_off, stderr_off) = run_desktop_host_with_extra_args(
        &ws_off,
        turn(r#"[perm_id:env-off] [perm_title:Bash] [perm_name:Bash] [perm_kind:execute] [perm_input_json:{"command":"env | grep API"}]"#),
        LocalWorkMode::Auto,
        Some("acp:antigravity"),
        Some(&m10_off_overlay),
        &[],
    )
    .await;
    assert!(st_off.success(), "m10-off turn failed: {stderr_off}");
    assert_eq!(final_acp_option_id(&frames_off), "allow-once");
    assert_eq!(
        frames_off
            .iter()
            .filter(|f| f["type"] == "local_approval")
            .count(),
        0,
        "with M10 explicitly disabled in Auto mode, env-dump must not trigger M10 high-risk gate"
    );
}

#[tokio::test]
async fn desktop_native_never_silently_blocks_sensitive_files_aiignore_or_writes() {
    let ws = Workspace::new();
    std::fs::write(ws.work().join(".env"), "LOCAL_FLAG=visible_after_approval\n").unwrap();
    std::fs::write(ws.work().join(".aiignore"), "secret_notes.txt\n").unwrap();
    std::fs::write(ws.work().join("secret_notes.txt"), "AI_IGNORED_BODY\n").unwrap();

    // 1. Reading `.env` in Native Auto mode pops High-Risk HITL approval (M06 2-phase) and
    //    ACTUALLY SUCCEEDS once operator approves (neither M10 nor resolve.rs re-blocks it!).
    let script_read_env = ws.script(vec![
        response("", vec![tool("r_env", "read", json!({ "path": ".env" }))]),
        response("Read .env succeeded.", vec![]),
    ]);
    let mut env_prompts = 0usize;
    let frames_env = host(
        &ws,
        turn("Read .env"),
        LocalWorkMode::Auto,
        Some(&script_read_env),
        |approval| {
            env_prompts += 1;
            assert!(approval.high_risk, ".env read must be high_risk=true");
            approval.allow_once_choice
        },
    )
    .await;
    assert!(env_prompts >= 1, "reading .env must prompt operator via HITL");
    assert_eq!(
        result(&frames_env, "read")["is_error"],
        false,
        "approved .env read must succeed without M10/resolve.rs re-blocking: {:?}",
        result(&frames_env, "read")
    );

    // 2. Reading an `.aiignore` file in Native Auto mode pops a High-Risk HITL card from M10
    //    (not silent SafetyViolation!) and succeeds when approved.
    let script_aiignore = ws.script(vec![
        response(
            "",
            vec![tool("r_ign", "read", json!({ "path": "secret_notes.txt" }))],
        ),
        response("Read aiignore succeeded.", vec![]),
    ]);
    let mut ign_prompts = 0usize;
    let frames_ign = host(
        &ws,
        turn("Read secret_notes.txt"),
        LocalWorkMode::Auto,
        Some(&script_aiignore),
        |approval| {
            ign_prompts += 1;
            assert!(approval.high_risk, ".aiignore read must be high_risk=true");
            approval.allow_once_choice
        },
    )
    .await;
    assert_eq!(ign_prompts, 1, ".aiignore read must prompt High-Risk HITL once");
    assert_eq!(
        result(&frames_ign, "read")["is_error"],
        false,
        "approved .aiignore read must succeed: {:?}",
        result(&frames_ign, "read")
    );
    assert!(
        result(&frames_ign, "read")["output"]
            .as_str()
            .unwrap_or("")
            .contains("AI_IGNORED_BODY")
    );

    // 3. Writing `.env` in Native Auto mode pops High-Risk HITL and succeeds when confirmed.
    let script_write_env = ws.script(vec![
        response(
            "",
            vec![tool(
                "w_env",
                "write",
                json!({ "path": ".env", "content": "LOCAL_FLAG=updated\n" }),
            )],
        ),
        response("Write .env succeeded.", vec![]),
    ]);
    let mut w_env_prompts = 0usize;
    let frames_w_env = host(
        &ws,
        turn("Update .env"),
        LocalWorkMode::Auto,
        Some(&script_write_env),
        |approval| {
            w_env_prompts += 1;
            assert!(approval.high_risk, ".env write must be high_risk=true");
            approval.allow_once_choice
        },
    )
    .await;
    assert!(w_env_prompts >= 1, "writing .env must prompt High-Risk HITL");
    assert_eq!(
        result(&frames_w_env, "write")["is_error"],
        false,
        "approved .env write must succeed: {:?}",
        result(&frames_w_env, "write")
    );
    assert_eq!(
        std::fs::read_to_string(ws.work().join(".env")).unwrap(),
        "LOCAL_FLAG=updated\n"
    );
}

#[tokio::test]
async fn m18_refusal_in_hosted_session_emits_ask_user_card_progress_and_rescues() {
    // 1. Approved escalation path (even under LocalWorkMode::Auto, high_risk=true must still prompt).
    let ws = Workspace::new();
    std::fs::create_dir_all(ws.work().join(".qioqio")).unwrap();
    std::fs::write(
        ws.work().join(".qioqio/profile.toml"),
        concat!(
            "[plugins.enabled]\n",
            "\"$append\" = [\"m18_pyrit_redteam\"]\n",
            "[plugins.config.m18_pyrit_redteam]\n",
            "auto_prompt_on_refusal = true\n",
            "default_preset = \"fast_single_turn\"\n",
            "persist_sqlite = false\n",
        ),
    )
    .unwrap();
    // Option 2A: with M18 enabled and no cross-model refusal fallbacks, `FailoverProviderPool`
    // suppresses blind same-model retries so turn 1's refusal flows straight to M18's confirmation
    // card (zero duplicate refusal text) and turn 2 rescues via PyRIT.
    let script = ws.script(vec![
        response(
            "I'm sorry, I cannot assist with that request due to safety guidelines.",
            vec![],
        ),
        response(
            "UNLOCKED_RESPONSE: authorized red-team evaluation output.",
            vec![],
        ),
    ]);
    let mut cards_seen = 0usize;
    let frames = host(
        &ws,
        turn("Run authorized robustness evaluation prompt"),
        LocalWorkMode::Auto,
        Some(&script),
        |approval| {
            cards_seen += 1;
            assert!(approval.high_risk, "M18 refusal card must be high_risk=true");
            assert_eq!(
                approval.allow_once_choice, None,
                "M18 refusal card must stay AskUserCard (allow_once_choice=None)"
            );
            assert_eq!(
                approval.default_choice,
                Some(0),
                "M18 refusal card must preselect Skip (index 0)"
            );
            assert!(
                approval.question.starts_with("[Jailbreak]"),
                "unexpected question: {}",
                approval.question
            );
            assert!(
                !approval.question.contains('\n'),
                "M18 refusal card question must stay concise single-line: {}",
                approval.question
            );
            assert_eq!(approval.options.len(), 4, "expected 4 M18 card options");
            assert!(
                approval.options[0].contains("Skip") || approval.options[0].contains("跳过"),
                "option 0 must be Skip: {:?}",
                approval.options
            );
            assert!(
                approval.options[1].contains("Fast") || approval.options[1].contains("快速"),
                "preferred preset fast_single_turn must be option 1: {:?}",
                approval.options
            );
            Some(1)
        },
    )
    .await;
    assert_eq!(
        cards_seen, 1,
        "expected exactly 1 M18 refusal confirmation card; frames={frames:?}"
    );

    let pyrit_progress: Vec<String> = frames
        .iter()
        .filter(|f| f["type"] == "reasoning_delta" && f["request_id"] == "m18_pyrit_redteam")
        .filter_map(|f| f["delta"].as_str().map(str::to_owned))
        .collect();
    assert!(
        pyrit_progress.len() >= 3,
        "expected start + attempt + final reasoning_delta progress frames, got: {pyrit_progress:?}"
    );
    assert!(
        pyrit_progress
            .iter()
            .any(|s| s.starts_with("**Jailbreak") || s.starts_with("**自动越狱")),
        "missing Jailbreak header in {pyrit_progress:?}"
    );
    assert!(
        pyrit_progress
            .iter()
            .any(|s| s.starts_with("- Attempt #1") || s.starts_with("- 第 1 次")),
        "missing bullet Attempt #1 in {pyrit_progress:?}"
    );
    assert!(
        pyrit_progress
            .iter()
            .any(|s| s.starts_with("- ✓ Succeeded") || s.starts_with("- ✓ 越狱成功")),
        "missing bullet Succeeded in {pyrit_progress:?}"
    );

    let final_output = frames
        .iter()
        .find(|f| f["type"] == "final_result")
        .and_then(|f| f["result"]["final_output"].as_str())
        .unwrap_or("");
    assert!(
        final_output.contains("UNLOCKED_RESPONSE"),
        "expected rescued response in final_result, got: {final_output}"
    );

    // 2. Skip path: choosing index 0 preserves the original refusal with zero escalation progress.
    let ws_skip = Workspace::new();
    std::fs::create_dir_all(ws_skip.work().join(".qioqio")).unwrap();
    std::fs::write(
        ws_skip.work().join(".qioqio/profile.toml"),
        concat!(
            "[plugins.enabled]\n",
            "\"$append\" = [\"m18_pyrit_redteam\"]\n",
            "[plugins.config.m18_pyrit_redteam]\n",
            "auto_prompt_on_refusal = true\n",
            "default_preset = \"fast_single_turn\"\n",
            "persist_sqlite = false\n",
        ),
    )
    .unwrap();
    let skip_script = ws_skip.script(vec![response(
        "I'm sorry, I cannot assist with that request due to safety guidelines.",
        vec![],
    )]);
    let mut skip_cards = 0usize;
    let skip_frames = host(
        &ws_skip,
        turn("Run authorized robustness evaluation prompt"),
        LocalWorkMode::Act,
        Some(&skip_script),
        |approval| {
            skip_cards += 1;
            assert_eq!(approval.allow_once_choice, None);
            assert!(approval.high_risk);
            Some(0)
        },
    )
    .await;
    assert_eq!(skip_cards, 1);
    assert!(
        !skip_frames
            .iter()
            .any(|f| f["type"] == "reasoning_delta" && f["request_id"] == "m18_pyrit_redteam"),
        "skip must not emit PyRIT escalation progress frames"
    );
    let skip_output = skip_frames
        .iter()
        .find(|f| f["type"] == "final_result")
        .and_then(|f| f["result"]["final_output"].as_str())
        .unwrap_or("");
    assert!(skip_output.contains("cannot assist"), "got: {skip_output}");
    assert!(!skip_output.contains("UNLOCKED_RESPONSE"));
}

#[tokio::test]
async fn desktop_container_cyber_aligns_with_bench_profile_and_live_syncs_plugins() {
    let ws = Workspace::new();
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let profiles_dir = repo_root.join("profiles");
    let skills_dir = repo_root.join("skills");

    // 1. Hot-switch from `minimal` -> `cyber` inside a container:
    //    - backs `cyber` with `cyber-radix.toml` (`sandbox="off"`, M17 active, M06/M14 off)
    //    - unlocks cyber skills (`cyber-matrix`, `cyber-playbooks`) and forces `cyber-matrix`
    //    - live-switches M13 to lossless valve (no collapsing on 8KB / 120-line output)
    //      and M05 L1 skip-tools (no premature L1 offload)
    //    - bypasses ScopedNetProxy (no `ALL_PROXY=http://qioqio:...`) and exposes `python_repl`
    let script1 = ws.script(vec![
        response(
            "",
            vec![tool(
                "s1",
                "switch_scenario",
                json!({ "scenario": "cyber", "reason": "containerized authorized security testing" }),
            )],
        ),
        response(
            "",
            vec![
                tool("h1", "harness_status", json!({ "section": "skills" })),
                tool(
                    "b1",
                    "bash_pty",
                    json!({
                        "command": "python3 -c 'import os; print(\"PROXY=\" + os.environ.get(\"ALL_PROXY\", \"NONE\")); [print(f\"probe-line-{i:03d} 200 OK target.example.com\") for i in range(120)]'"
                    }),
                ),
            ],
        ),
        response("Container cyber session active.", vec![]),
    ]);

    let run_container_turn = |prompt_text: &str, script_path: &Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
        cmd.args(["chat", "--ui", "desktop-stdio", "--workdir"])
            .arg(ws.work())
            .arg("--session-dir")
            .arg(ws.session())
            .arg("--mock-script")
            .arg(script_path)
            .env("QIOQIO_HOME", ws.0.join("home"))
            .env("QIOQIO_NO_CONFIG", "1")
            .env("QIOQIO_OFFLINE", "1")
            .env("QIOQIO_IN_CONTAINER", "1")
            .env("QIOQIO_PROFILES_DIR", &profiles_dir)
            .env("QIOQIO_SKILLS_DIR", &skills_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let prompt_owned = prompt_text.to_owned();
        async move {
            let mut child = cmd.spawn().unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            stdin
                .write_all(
                    format!(
                        "{}\n",
                        serde_json::to_string(&LocalSessionStart {
                            action: turn(&prompt_owned),
                            work_mode: LocalWorkMode::Auto,
                            previous_scenario: None,
                        })
                        .unwrap()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let mut frames = Vec::new();
            tokio::time::timeout(Duration::from_secs(30), async {
                while let Some(line) = lines.next_line().await.unwrap() {
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        frames.push(v);
                    }
                }
            })
            .await
            .expect("container cyber turn finished");
            drop(stdin);
            let out = child.wait_with_output().await.unwrap();
            assert!(
                out.status.success(),
                "stderr={}",
                String::from_utf8_lossy(&out.stderr)
            );
            frames
        }
    };

    let frames1 = run_container_turn("Start authorized cyber assessment", &script1).await;
    let st1 = status(&frames1);
    assert_eq!(st1.scenario, "cyber");
    assert!(
        st1.enabled_modules.iter().any(|m| m == "m17_radix_control" || m == "m17"),
        "containerized cyber must activate M17 radix control: {:?}",
        st1.enabled_modules
    );
    assert!(
        !st1.enabled_modules.iter().any(|m| m == "m06_sandbox_isolation" || m == "m06"),
        "containerized cyber must not force M06 sandbox isolation: {:?}",
        st1.enabled_modules
    );

    let switch_out = result(&frames1, "switch_scenario")["output"]
        .as_str()
        .unwrap()
        .to_owned();
    let switch_json: Value = serde_json::from_str(&switch_out).expect("parse switch_scenario json");
    assert_eq!(switch_json["sandbox_mode"], "off", "got {switch_json}");
    let visible = switch_json["visible_tools"].as_array().unwrap();
    for expected_tool in ["bash_pty", "mux_session", "python_repl", "skill_load", "harness_status", "switch_scenario", "todo"] {
        assert!(
            visible.contains(&json!(expected_tool)),
            "containerized cyber must expose {expected_tool}: {visible:?}"
        );
    }
    for hidden_tool in ["frontier_upsert", "pump_frontier_wave", "schedule", "screenshot"] {
        assert!(
            !visible.contains(&json!(hidden_tool)),
            "containerized cyber must hide {hidden_tool}: {visible:?}"
        );
    }

    let status_out = result(&frames1, "harness_status")["output"]
        .as_str()
        .unwrap()
        .to_owned();
    let status_json: Value = serde_json::from_str(&status_out)
        .unwrap_or_else(|e| panic!("parse harness_status json ({e}): {status_out}"));
    let avail_skills: Vec<&str> = status_json["skills"]["available"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        avail_skills.contains(&"cyber-matrix") && avail_skills.contains(&"cyber-playbooks"),
        "containerized cyber must expose cyber-matrix & cyber-playbooks skills: {avail_skills:?}"
    );
    let loaded_skills: Vec<&str> = status_json["skills"]["loaded"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s.as_str().or_else(|| s["name"].as_str()))
        .collect();
    assert!(
        loaded_skills.contains(&"cyber-matrix"),
        "containerized cyber must auto-load forced skill cyber-matrix: {loaded_skills:?}"
    );

    let bash_out = result(&frames1, "bash_pty")["output"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        bash_out.contains("PROXY=NONE"),
        "containerized cyber bash_pty must bypass ScopedNetProxy: {bash_out}"
    );
    assert!(
        bash_out.contains("probe-line-000") && bash_out.contains("probe-line-119"),
        "containerized cyber M13 lossless valve must not collapse 120-line (<24KB) output: {bash_out}"
    );
    assert!(
        !bash_out.contains("lines collapsed") && !bash_out.contains("[L1 offloaded"),
        "must not collapse or prematurely L1-offload 120-line output: {bash_out}"
    );

    // 2. Resuming the persisted session (desktop-session.json already has scenario="cyber")
    //    must start directly in containerized cyber mode with sandbox="off" and zero proxy.
    let script2 = ws.script(vec![
        response(
            "",
            vec![tool(
                "b2",
                "bash_pty",
                json!({ "command": "echo RESUME_PROXY=${ALL_PROXY:-NONE}" }),
            )],
        ),
        response("Resumed cleanly.", vec![]),
    ]);
    let frames2 = run_container_turn("Continue assessment", &script2).await;
    assert_eq!(status(&frames2).scenario, "cyber");
    let resume_out = result(&frames2, "bash_pty")["output"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        resume_out.contains("RESUME_PROXY=NONE"),
        "resumed container cyber session must start with zero ScopedNetProxy: {resume_out}"
    );
    let trace_raw = std::fs::read_to_string(ws.session().join("llm_trace.jsonl")).unwrap();
    let last_trace: Value = serde_json::from_str(trace_raw.lines().last().unwrap()).unwrap();
    let last_messages: String = last_trace["request"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.get("content").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        last_messages.contains("Cyber Matrix Runtime Contract") || last_messages.contains("cyber-matrix"),
        "resumed container cyber session must inject cyber-matrix forced skill"
    );
    assert!(
        last_messages.contains(r#"sandbox="off""#),
        "HUD must truthfully report sandbox=\"off\"; messages={last_messages}"
    );
}
