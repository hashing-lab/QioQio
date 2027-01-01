//! Offline end-to-end integration tests for Multi-Agent Room (`desktop-stdio` + M11 Dual-Tier Bridge).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use qioqio_core::SessionId;
use qioqio_daemon::local_session::{
    LocalSessionAction, LocalSessionInput, LocalSessionStart, LocalWorkMode, RoomMemberSpec,
    RoomTaskIsolation,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

struct RoomWorkspace(PathBuf);

impl RoomWorkspace {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("qioqio-room-e2e-{label}-{}", SessionId::new()));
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

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    fn write_script(&self, name: &str, turns: Vec<Value>) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "turns": turns,
            }))
            .unwrap(),
        )
        .unwrap();
        path
    }
}

impl Drop for RoomWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mock_response(role: &str, content: &str, tool_calls: Vec<Value>) -> Value {
    json!({
        "role": role,
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": content,
            "finish_reason": if tool_calls.is_empty() { "stop" } else { "tool_calls" },
            "tool_calls": tool_calls,
            "usage": { "input_tokens": 20, "output_tokens": 10 },
        }
    })
}

fn member_spec(id: &str, handle: &str, is_lead: bool) -> RoomMemberSpec {
    RoomMemberSpec {
        id: id.to_owned(),
        handle: handle.to_owned(),
        display_name: handle.to_owned(),
        executor: "native".to_owned(),
        provider: None,
        model_id: None,
        effort: None,
        role_prompt: Some(format!("You are @{handle} in the multi-agent room.")),
        read_only: false,
        is_lead,
        context_window: None,
    }
}

struct RoomProcess {
    child: Child,
    stdin: ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}

impl RoomProcess {
    async fn spawn(ws: &RoomWorkspace, script: &Path, delay_ms: u64) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
        cmd.args(["chat", "--ui", "desktop-stdio", "--workdir"])
            .arg(ws.work())
            .arg("--session-dir")
            .arg(ws.session())
            .arg("--mock-script")
            .arg(script)
            .env("QIOQIO_HOME", ws.home())
            .env("QIOQIO_NO_CONFIG", "1")
            .env("QIOQIO_OFFLINE", "1")
            .env_remove("QIOQIO_BLACKBOARD_PATH")
            .env_remove("QIOQIO_UNTRUSTED_REPO")
            .env_remove("QIOQIO_ADAPTIVE_PLUGINS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if delay_ms > 0 {
            cmd.env("QIOQIO_MOCK_RESPONSE_DELAY_MS", delay_ms.to_string());
        }
        let mut child = cmd.spawn().expect("spawn qioqio-harness desktop-stdio");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let lines = BufReader::new(stdout).lines();
        Self { child, stdin, lines }
    }

    async fn send_json(&mut self, value: &impl serde::Serialize) {
        let mut encoded = serde_json::to_string(value).unwrap();
        encoded.push('\n');
        self.stdin.write_all(encoded.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn next_frame(&mut self) -> Option<Value> {
        let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line())
            .await
            .expect("timed out waiting for desktop-stdio room frame")
            .expect("read stdout line")?;
        let frame: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON line '{line}': {e}"));
        Some(frame)
    }

    async fn read_until(&mut self, mut predicate: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let mut collected = Vec::new();
        while let Some(frame) = self.next_frame().await {
            let done = predicate(&frame);
            collected.push(frame);
            if done {
                break;
            }
        }
        collected
    }

    async fn finish_and_assert_ok(self) -> String {
        drop(self.stdin);
        let out = tokio::time::timeout(Duration::from_secs(15), self.child.wait_with_output())
            .await
            .expect("room host exit timed out")
            .expect("wait_with_output");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "room host failed: {stderr}");
        stderr
    }
}

#[tokio::test]
async fn room_ready_delta_propagation_upsert_reset_and_close() {
    let ws = RoomWorkspace::new("lifecycle");
    let script = ws.write_script(
        "mock.json",
        vec![
            mock_response(
                "coder",
                "CODER_PATCH_COMPLETE: refactored oauth token refresh in auth.rs",
                Vec::new(),
            ),
            mock_response(
                "reviewer",
                "REVIEWER_VERIFIED: checked coder oauth refresh",
                Vec::new(),
            ),
            mock_response(
                "tester",
                "TESTER_READY: smoke tests green",
                Vec::new(),
            ),
        ],
    );

    let mut proc = RoomProcess::spawn(&ws, &script, 0).await;
    proc.send_json(&LocalSessionStart {
        work_mode: LocalWorkMode::Act,
        previous_scenario: None,
        action: LocalSessionAction::RoomSession {
            members: vec![
                member_spec("m-coder", "coder", false),
                member_spec("m-reviewer", "reviewer", false),
            ],
            default_target_member_id: Some("m-coder".to_owned()),
        },
    })
    .await;

    // 1. Expect RoomReady.
    let ready = proc.next_frame().await.expect("RoomReady frame");
    assert_eq!(ready["type"], "room_ready");
    assert_eq!(ready["latest_seq"], 0);
    assert_eq!(ready["members"].as_array().unwrap().len(), 2);

    // 2. RoomSend to @coder.
    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "req-1".to_owned(),
        prompt: "Fix oauth refresh".to_owned(),
        target_member_ids: vec!["m-coder".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;

    let coder_frames = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-coder")
        .await;
    let coder_done = coder_frames.last().unwrap();
    assert!(coder_done["error"].is_null(), "coder error: {coder_done}");
    assert!(
        coder_done["final_text"]
            .as_str()
            .unwrap()
            .contains("CODER_PATCH_COMPLETE")
    );
    assert!(
        coder_frames
            .iter()
            .any(|f| f["type"] == "room_feed_appended" && f["entry"]["member_id"] == "m-coder"),
        "expected RoomFeedAppended for @coder reply"
    );

    // 3. RoomSend to @reviewer -> verify @reviewer receives <room_delta> containing @coder's reply.
    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "req-2".to_owned(),
        prompt: "Review the patch".to_owned(),
        target_member_ids: vec!["m-reviewer".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;

    let rev_frames = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-reviewer")
        .await;
    let rev_done = rev_frames.last().unwrap();
    assert!(rev_done["error"].is_null(), "reviewer error: {rev_done}");
    assert!(
        rev_done["final_text"]
            .as_str()
            .unwrap()
            .contains("REVIEWER_VERIFIED")
    );

    // Inspect @reviewer's persisted event log to prove <room_delta> carried @coder's reply.
    let reviewer_log_path = ws.session().join("members/m-reviewer/events.jsonl");
    let reviewer_log = std::fs::read_to_string(&reviewer_log_path)
        .expect("reviewer isolated events.jsonl must exist");
    assert!(
        reviewer_log.contains("<room_delta"),
        "expected <room_delta> in reviewer log: {reviewer_log}"
    );
    assert!(
        reviewer_log.contains("CODER_PATCH_COMPLETE: refactored oauth token refresh in auth.rs"),
        "expected @coder's reply in @reviewer's <room_delta>: {reviewer_log}"
    );

    // 4. RoomUpsertMember adding @tester, then dispatch via inline @tester mention.
    proc.send_json(&LocalSessionInput::RoomUpsertMember {
        member: member_spec("m-tester", "tester", false),
    })
    .await;
    let upsert_frames = proc
        .read_until(|f| f["type"] == "room_member_status" && f["member_id"] == "m-tester")
        .await;
    assert_eq!(upsert_frames.last().unwrap()["state"], "idle");

    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "req-3".to_owned(),
        prompt: "@tester run smoke tests".to_owned(),
        target_member_ids: Vec::new(),
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;
    let tester_frames = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-tester")
        .await;
    assert!(
        tester_frames
            .last()
            .unwrap()["final_text"]
            .as_str()
            .unwrap()
            .contains("TESTER_READY")
    );

    // 5. RoomResetMember clears @coder's isolated subdir.
    let coder_dir = ws.session().join("members/m-coder");
    assert!(coder_dir.join("events.jsonl").is_file());
    proc.send_json(&LocalSessionInput::RoomResetMember {
        member_id: "m-coder".to_owned(),
    })
    .await;
    let _ = proc
        .read_until(|f| {
            f["type"] == "room_member_status"
                && f["member_id"] == "m-coder"
                && f["state"] == "idle"
        })
        .await;
    assert!(
        !coder_dir.exists(),
        "RoomResetMember must remove member subdir '{}'",
        coder_dir.display()
    );

    // 6. RoomClose -> LocalDone.
    proc.send_json(&LocalSessionInput::RoomClose).await;
    let closing = proc.read_until(|f| f["type"] == "local_done").await;
    assert_eq!(closing.last().unwrap()["type"], "local_done");

    let stderr = proc.finish_and_assert_ok().await;
    assert!(!stderr.contains("prefix_mutation"), "unexpected prefix mutation: {stderr}");

    // Verify room_feed.jsonl persisted monotonic seqs.
    let feed_raw = std::fs::read_to_string(ws.session().join("room_feed.jsonl")).unwrap();
    let seqs: Vec<u64> = feed_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6]);
}

#[tokio::test]
async fn room_executes_concurrent_members_without_interleaving_frames() {
    let ws = RoomWorkspace::new("concurrent");
    let script = ws.write_script(
        "mock.json",
        vec![
            mock_response("coder", "CONCURRENT_CODER_DONE", Vec::new()),
            mock_response("reviewer", "CONCURRENT_REVIEWER_DONE", Vec::new()),
        ],
    );

    // Non-zero mock response delay ensures both turns overlap in flight.
    let mut proc = RoomProcess::spawn(&ws, &script, 180).await;
    proc.send_json(&LocalSessionStart {
        work_mode: LocalWorkMode::Act,
        previous_scenario: None,
        action: LocalSessionAction::RoomSession {
            members: vec![
                member_spec("m-coder", "coder", false),
                member_spec("m-reviewer", "reviewer", false),
            ],
            default_target_member_id: None,
        },
    })
    .await;

    let ready = proc.next_frame().await.expect("RoomReady");
    assert_eq!(ready["type"], "room_ready");

    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "req-conc".to_owned(),
        prompt: "@coder @reviewer inspect auth concurrently".to_owned(),
        target_member_ids: vec!["m-coder".to_owned(), "m-reviewer".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;

    let mut finished_ids = std::collections::BTreeSet::new();
    let mut started_before_any_finish = std::collections::BTreeSet::new();
    let mut all_frames = Vec::new();
    while finished_ids.len() < 2 {
        let frame = proc.next_frame().await.expect("frame before both finished");
        if frame["type"] == "room_member_turn_started" && finished_ids.is_empty() {
            started_before_any_finish.insert(frame["member_id"].as_str().unwrap().to_owned());
        }
        if frame["type"] == "room_member_turn_finished" {
            assert!(frame["error"].is_null(), "unexpected member error: {frame}");
            finished_ids.insert(frame["member_id"].as_str().unwrap().to_owned());
        }
        all_frames.push(frame);
    }

    assert_eq!(finished_ids.len(), 2);
    assert_eq!(
        started_before_any_finish.len(),
        2,
        "expected both members to start concurrently before either finished; frames={all_frames:?}"
    );

    proc.send_json(&LocalSessionInput::RoomClose).await;
    let closing = proc.read_until(|f| f["type"] == "local_done").await;
    assert_eq!(closing.last().unwrap()["type"], "local_done");
    let _ = proc.finish_and_assert_ok().await;
}

#[tokio::test]
async fn room_lead_dispatches_named_member_via_m11_dual_tier_bridge() {
    let ws = RoomWorkspace::new("lead-dispatch");
    let script = ws.write_script(
        "mock.json",
        vec![
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "call-spawn-coder",
                    "name": "spawn_subagent",
                    "arguments": {
                        "roster_role": "coder",
                        "background": true,
                        "isolation": "shared",
                        "task": "Verify auth module"
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "call-wait-any",
                    "name": "wait_subagent",
                    "arguments": {
                        "wait_any": true,
                        "timeout_secs": 10
                    }
                })],
            ),
            mock_response("lead", "LEAD_SYNTHESIS: @coder verified auth module", Vec::new()),
            mock_response("coder", "CODER_DELEGATED_OK: auth module clean", Vec::new()),
        ],
    );

    let mut proc = RoomProcess::spawn(&ws, &script, 0).await;
    proc.send_json(&LocalSessionStart {
        work_mode: LocalWorkMode::Act,
        previous_scenario: None,
        action: LocalSessionAction::RoomSession {
            members: vec![
                member_spec("m-lead", "lead", true),
                member_spec("m-coder", "coder", false),
            ],
            default_target_member_id: Some("m-lead".to_owned()),
        },
    })
    .await;

    let ready = proc.next_frame().await.expect("RoomReady");
    assert_eq!(ready["type"], "room_ready");

    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "req-lead".to_owned(),
        prompt: "Coordinate auth verification with @coder".to_owned(),
        target_member_ids: vec!["m-lead".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;

    let frames = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-lead")
        .await;

    let coder_finished = frames
        .iter()
        .find(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-coder")
        .expect("expected @coder to execute as a real room member when dispatched by @lead");
    assert!(
        coder_finished["final_text"]
            .as_str()
            .unwrap()
            .contains("CODER_DELEGATED_OK")
    );
    let lead_finished = frames.last().unwrap();
    assert!(
        lead_finished["final_text"]
            .as_str()
            .unwrap()
            .contains("LEAD_SYNTHESIS")
    );

    proc.send_json(&LocalSessionInput::RoomClose).await;
    let closing = proc.read_until(|f| f["type"] == "local_done").await;
    assert_eq!(closing.last().unwrap()["type"], "local_done");
    let _ = proc.finish_and_assert_ok().await;
}

#[tokio::test]
async fn room_host_restart_generates_unique_turn_ids_and_readonly_member_skips_core_plan() {
    let ws = RoomWorkspace::new("restart-readonly");
    let script1 = ws.write_script(
        "mock1.json",
        vec![
            mock_response("lead", "LEAD_FIRST_REPLY", Vec::new()),
            mock_response("reviewer", "REVIEWER_CASUAL_REPLY", Vec::new()),
        ],
    );
    let script2 = ws.write_script(
        "mock2.json",
        vec![mock_response("lead", "LEAD_AFTER_RESTART", Vec::new())],
    );

    let mut reviewer = member_spec("m-reviewer", "reviewer", false);
    reviewer.read_only = true;
    let members = vec![member_spec("m-lead", "lead", true), reviewer];

    // Session 1: @lead speaks, then read-only @reviewer speaks.
    let mut proc1 = RoomProcess::spawn(&ws, &script1, 0).await;
    proc1
        .send_json(&LocalSessionStart {
            work_mode: LocalWorkMode::Act,
            previous_scenario: None,
            action: LocalSessionAction::RoomSession {
                members: members.clone(),
                default_target_member_id: Some("m-lead".to_owned()),
            },
        })
        .await;
    let _ = proc1.next_frame().await.expect("RoomReady 1");

    proc1
        .send_json(&LocalSessionInput::RoomSend {
            request_id: "r1".to_owned(),
            prompt: "hello lead".to_owned(),
            target_member_ids: vec!["m-lead".to_owned()],
            isolation: RoomTaskIsolation::Shared,
            task_label: None,
            private: false,
        })
        .await;
    let lead1_frames = proc1
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-lead")
        .await;
    let lead1_turn_id = lead1_frames.last().unwrap()["turn_id"]
        .as_str()
        .unwrap()
        .to_owned();

    proc1
        .send_json(&LocalSessionInput::RoomSend {
            request_id: "r2".to_owned(),
            prompt: "@reviewer are you idle?".to_owned(),
            target_member_ids: vec!["m-reviewer".to_owned()],
            isolation: RoomTaskIsolation::Shared,
            task_label: None,
            private: false,
        })
        .await;
    let rev_frames = proc1
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-reviewer")
        .await;
    assert!(rev_frames.last().unwrap()["error"].is_null());

    proc1.send_json(&LocalSessionInput::RoomClose).await;
    let _ = proc1.read_until(|f| f["type"] == "local_done").await;
    let _ = proc1.finish_and_assert_ok().await;

    // Session 2 (Room Host restart on same session_dir): @lead must receive a distinct turn_id,
    // must NOT see spurious `core:plan` from read-only @reviewer, and must NOT be re-fed seq 1.
    let mut proc2 = RoomProcess::spawn(&ws, &script2, 0).await;
    proc2
        .send_json(&LocalSessionStart {
            work_mode: LocalWorkMode::Act,
            previous_scenario: None,
            action: LocalSessionAction::RoomSession {
                members,
                default_target_member_id: Some("m-lead".to_owned()),
            },
        })
        .await;
    let ready2 = proc2.next_frame().await.expect("RoomReady 2");
    assert_eq!(ready2["latest_seq"], 4);

    proc2
        .send_json(&LocalSessionInput::RoomSend {
            request_id: "r3".to_owned(),
            prompt: "what did reviewer say?".to_owned(),
            target_member_ids: vec!["m-lead".to_owned()],
            isolation: RoomTaskIsolation::Shared,
            task_label: None,
            private: false,
        })
        .await;
    let lead2_frames = proc2
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-lead")
        .await;
    let lead2_turn_id = lead2_frames.last().unwrap()["turn_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(
        lead1_turn_id, lead2_turn_id,
        "restarted Room Host must never reuse turn_id '{lead1_turn_id}'"
    );

    proc2.send_json(&LocalSessionInput::RoomClose).await;
    let _ = proc2.read_until(|f| f["type"] == "local_done").await;
    let _ = proc2.finish_and_assert_ok().await;

    let lead_log = std::fs::read_to_string(ws.session().join("members/m-lead/events.jsonl"))
        .expect("lead events.jsonl");
    assert!(
        lead_log.contains("REVIEWER_CASUAL_REPLY"),
        "lead should see reviewer reply in delta after restart"
    );
    assert!(
        !lead_log.contains("core:plan"),
        "read-only reviewer casual reply must NOT pollute shared blackboard with core:plan: {lead_log}"
    );
    assert!(
        !lead_log.contains("[#1 user -> @lead]: hello lead"),
        "lead must NOT be re-fed seq 1 it already answered before restart: {lead_log}"
    );
}

#[tokio::test]
async fn room_shared_blackboard_deletion_never_resurrects_from_stale_member_files() {
    let ws = RoomWorkspace::new("shared-bb-delete");

    // Pre-seed a stale legacy per-member blackboard.jsonl containing junk `core:plan`.
    // Because all Native room members now bind directly to the authoritative shared SQLite
    // store, waking @reviewer must NEVER resurrect this stale file into the room blackboard.
    let stale_rev_dir = ws.session().join("members/m-reviewer");
    std::fs::create_dir_all(&stale_rev_dir).unwrap();
    std::fs::write(
        stale_rev_dir.join("blackboard.jsonl"),
        "{\"key\":\"core:plan\",\"layer\":\"core\",\"kind\":\"plan\",\"value\":{\"plan_markdown\":\"stale junk\"},\"version\":1,\"author\":\"reviewer\",\"updated_at\":\"2099-01-01T00:00:00Z\",\"lease\":null}\n",
    )
    .unwrap();

    let script = ws.write_script(
        "mock_bb.json",
        vec![
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "call-bb-write",
                    "name": "bb_write",
                    "arguments": {
                        "key": "working:temp_note",
                        "layer": "working",
                        "kind": "note",
                        "value": "ephemeral"
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "call-bb-del",
                    "name": "bb_delete",
                    "arguments": {
                        "key": "working:temp_note"
                    }
                })],
            ),
            mock_response("lead", "CLEANED_UP", Vec::new()),
            mock_response("reviewer", "REVIEWER_OK", Vec::new()),
        ],
    );

    let mut reviewer = member_spec("m-reviewer", "reviewer", false);
    reviewer.read_only = true;
    let members = vec![member_spec("m-lead", "lead", true), reviewer];

    let mut proc = RoomProcess::spawn(&ws, &script, 0).await;
    proc.send_json(&LocalSessionStart {
        work_mode: LocalWorkMode::Act,
        previous_scenario: None,
        action: LocalSessionAction::RoomSession {
            members,
            default_target_member_id: Some("m-lead".to_owned()),
        },
    })
    .await;
    let _ = proc.next_frame().await.expect("RoomReady");

    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "r1".to_owned(),
        prompt: "write and delete temp note".to_owned(),
        target_member_ids: vec!["m-lead".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;
    let lead_done = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-lead")
        .await;
    assert!(lead_done.last().unwrap()["error"].is_null());

    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "r2".to_owned(),
        prompt: "@reviewer check status".to_owned(),
        target_member_ids: vec!["m-reviewer".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;
    let rev_done = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-reviewer")
        .await;
    assert!(rev_done.last().unwrap()["error"].is_null());

    proc.send_json(&LocalSessionInput::RoomClose).await;
    let _ = proc.read_until(|f| f["type"] == "local_done").await;
    let _ = proc.finish_and_assert_ok().await;

    let bb_path = ws.session().join("blackboard/blackboard.sqlite");
    let store = qioqio_plugins::SqliteWalStore::open(&bb_path).expect("open shared sqlite bb");
    use qioqio_core::BlackboardStore as _;
    assert!(
        store.read("core:plan").await.unwrap().is_none(),
        "stale per-member core:plan must NEVER be resurrected into shared blackboard"
    );
    assert!(
        store.read("working:temp_note").await.unwrap().is_none(),
        "deleted working:temp_note must stay deleted in shared blackboard"
    );
}

#[tokio::test]
async fn room_injects_room_context_and_carries_over_prior_single_agent_events() {
    let ws = RoomWorkspace::new("room-context-seed");

    // Pre-populate a single-agent `events.jsonl` in the session dir (simulating a 1:1
    // conversation that was upgraded to a Multi-Agent Room).
    std::fs::create_dir_all(ws.session()).unwrap();
    let e1 = qioqio_core::EventEnvelope::new(
        None,
        qioqio_core::AgentId::new(),
        qioqio_core::ExecutorKind::Native,
        qioqio_core::EventPayload::UserInput {
            content: "Prior 1:1 question: inspect browser capability".to_owned(),
            metadata: Default::default(),
        },
    );
    let e2 = qioqio_core::EventEnvelope::new(
        Some(e1.id.clone()),
        qioqio_core::AgentId::new(),
        qioqio_core::ExecutorKind::Native,
        qioqio_core::EventPayload::ModelResponse {
            model: "mock-model".to_owned(),
            content: "Prior 1:1 answer: headless screenshot is available".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: Default::default(),
            finish_reason: qioqio_core::FinishReason::Stop,
            opaque_state: None,
        },
    );
    let mut raw_events = String::new();
    raw_events.push_str(&serde_json::to_string(&e1).unwrap());
    raw_events.push('\n');
    raw_events.push_str(&serde_json::to_string(&e2).unwrap());
    raw_events.push('\n');
    std::fs::write(ws.session().join("events.jsonl"), raw_events).unwrap();
    std::fs::write(
        ws.session().join("events.jsonl.head"),
        serde_json::to_string(&json!({ "head": e2.id })).unwrap(),
    )
    .unwrap();

    let script = ws.write_script(
        "mock_ctx.json",
        vec![
            mock_response("qioqio", "LEAD_SEES_ROOM_AND_HISTORY", Vec::new()),
            mock_response("qioqio2", "PEER_SEES_ROOM_AND_HISTORY", Vec::new()),
        ],
    );

    let mut proc = RoomProcess::spawn(&ws, &script, 0).await;
    proc.send_json(&LocalSessionStart {
        work_mode: LocalWorkMode::Act,
        previous_scenario: None,
        action: LocalSessionAction::RoomSession {
            members: vec![
                member_spec("member-qioqio", "qioqio", true),
                member_spec("member-qioqio2", "qioqio2", false),
            ],
            default_target_member_id: Some("member-qioqio".to_owned()),
        },
    })
    .await;

    let ready = proc.next_frame().await.expect("RoomReady");
    assert_eq!(ready["type"], "room_ready");
    assert_eq!(
        ready["latest_seq"], 2,
        "expected 2 seeded entries from prior single-agent events.jsonl: {ready}"
    );

    // First room turn to promoted Lead @qioqio.
    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "r-ctx-1".to_owned(),
        prompt: "Who is in this room and what did we discuss before?".to_owned(),
        target_member_ids: vec!["member-qioqio".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;
    let lead_done = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "member-qioqio")
        .await;
    assert!(lead_done.last().unwrap()["error"].is_null());

    // First room turn to peer @qioqio2.
    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "r-ctx-2".to_owned(),
        prompt: "Join the conversation".to_owned(),
        target_member_ids: vec!["member-qioqio2".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;
    let peer_done = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "member-qioqio2")
        .await;
    assert!(peer_done.last().unwrap()["error"].is_null());

    proc.send_json(&LocalSessionInput::RoomClose).await;
    let _ = proc.read_until(|f| f["type"] == "local_done").await;
    let stderr = proc.finish_and_assert_ok().await;
    assert!(!stderr.contains("prefix_mutation"), "unexpected prefix mutation: {stderr}");

    let lead_log =
        std::fs::read_to_string(ws.session().join("members/member-qioqio/events.jsonl")).unwrap();
    assert!(lead_log.contains("<room_context>"), "lead missing <room_context>: {lead_log}");
    assert!(lead_log.contains("You are @qioqio"), "lead missing self identity: {lead_log}");
    assert!(lead_log.contains("@qioqio2"), "lead missing peer roster entry: {lead_log}");
    assert!(
        lead_log.contains("spawn_subagent"),
        "lead missing delegation hint: {lead_log}"
    );
    assert!(
        lead_log.contains("Prior 1:1 question: inspect browser capability"),
        "lead missing seeded prior user turn: {lead_log}"
    );
    assert!(
        lead_log.contains("Prior 1:1 answer: headless screenshot is available"),
        "lead missing seeded prior assistant turn: {lead_log}"
    );

    let peer_log =
        std::fs::read_to_string(ws.session().join("members/member-qioqio2/events.jsonl")).unwrap();
    assert!(peer_log.contains("<room_context>"), "peer missing <room_context>: {peer_log}");
    assert!(peer_log.contains("You are @qioqio2"), "peer missing self identity: {peer_log}");
    assert!(peer_log.contains("@qioqio"), "peer missing lead roster entry: {peer_log}");
    assert!(
        peer_log.contains("Prior 1:1 question: inspect browser capability"),
        "peer missing seeded prior single-agent history: {peer_log}"
    );
}

#[tokio::test]
async fn room_steer_delivers_mid_flight_and_falls_back_when_member_is_idle() {
    let ws = RoomWorkspace::new("room-steer-delivery");
    let script = ws.write_script(
        "mock_steer.json",
        vec![
            // Turn 1: cold spawn + early steer delivered before first LLM call (startup race).
            mock_response("coder", "WARMUP_WITH_EARLY_STEER", Vec::new()),
            // Turn 2 step 1 & step 2: warm member mid-flight text-only LLM call receives steer
            // while inside the 350ms LLM wait -> engine drains steer at outer loop and replies.
            mock_response("coder", "INITIAL_STEP_BEFORE_STEER", Vec::new()),
            mock_response("coder", "STEER_APPLIED_CACHE_ONLY", Vec::new()),
            // Turn 3: RoomSteer after member went Idle -> falls back to spawning a real turn.
            mock_response("coder", "IDLE_FALLBACK_STEER_REPLY", Vec::new()),
        ],
    );

    // 350ms mock LLM delay gives a deterministic mid-flight window to send `RoomSteer` while
    // `@coder` is executing a text-only response step (no tool calls).
    let mut proc = RoomProcess::spawn(&ws, &script, 350).await;
    proc.send_json(&LocalSessionStart {
        work_mode: LocalWorkMode::Act,
        previous_scenario: None,
        action: LocalSessionAction::RoomSession {
            members: vec![
                member_spec("m-coder", "coder", false),
                member_spec("m-reviewer", "reviewer", false),
            ],
            default_target_member_id: Some("m-coder".to_owned()),
        },
    })
    .await;

    let ready = proc.next_frame().await.expect("RoomReady");
    assert_eq!(ready["type"], "room_ready");

    // 1. Cold-start spawn race: send `RoomSteer` immediately after `room_member_turn_started`
    //    (while `spawn_native_member` may still be initializing before `active_control` is set).
    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "u-init-0".to_owned(),
        prompt: "Warm up coder slot".to_owned(),
        target_member_ids: vec!["m-coder".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;
    let _started0 = proc
        .read_until(|f| f["type"] == "room_member_turn_started" && f["member_id"] == "m-coder")
        .await;
    proc.send_json(&LocalSessionInput::RoomSteer {
        member_id: "m-coder".to_owned(),
        prompt: "EARLY_SPAWN_STEER_NOTE".to_owned(),
        request_id: Some("u-steer-0".to_owned()),
        private: false,
    })
    .await;
    let warmup_frames = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-coder")
        .await;
    assert!(
        !warmup_frames.iter().any(|f| {
            f["type"] == "local_notice"
                && f["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("not currently running"))
        }),
        "early startup steer must never be dropped: {warmup_frames:?}"
    );
    let _idle0 = proc
        .read_until(|f| {
            f["type"] == "room_member_status"
                && f["member_id"] == "m-coder"
                && f["state"] == "idle"
        })
        .await;

    // 2. Warm mid-flight text-only steer: runtime is already spawned, so waiting 100ms after
    //    `room_member_turn_started` guarantees the engine is actively inside the 350ms mock LLM
    //    call (past the top-of-loop drain). Our outer-loop steer drain must catch it and run step 2.
    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "u-init-1".to_owned(),
        prompt: "Refactor the whole auth layer".to_owned(),
        target_member_ids: vec!["m-coder".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;
    let _started1 = proc
        .read_until(|f| f["type"] == "room_member_turn_started" && f["member_id"] == "m-coder")
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    proc.send_json(&LocalSessionInput::RoomSteer {
        member_id: "m-coder".to_owned(),
        prompt: "Only change the cache layer, do not touch login".to_owned(),
        request_id: Some("u-steer-1".to_owned()),
        private: false,
    })
    .await;

    let steered_frames = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-coder")
        .await;
    assert!(
        steered_frames.iter().any(|f| {
            f["type"] == "room_feed_appended"
                && f["entry"]["kind"] == "user"
                && f["entry"]["request_id"] == "u-steer-1"
        }),
        "expected public RoomSteer to append RoomFeedAppended anchored to u-steer-1: {steered_frames:?}"
    );
    let done1 = steered_frames.last().unwrap();
    assert!(done1["error"].is_null(), "unexpected steer error: {done1}");
    assert_eq!(
        done1["final_text"].as_str(),
        Some("STEER_APPLIED_CACHE_ONLY"),
        "expected Native engine to drain mid-flight steer before stopping and produce steered reply: {done1}"
    );

    let _idle1 = proc
        .read_until(|f| {
            f["type"] == "room_member_status"
                && f["member_id"] == "m-coder"
                && f["state"] == "idle"
        })
        .await;

    // 3. Send `RoomSteer` AFTER `@coder` is already Idle -> must fall back to dispatching a real
    //    turn rather than silently dropping with a "not currently running" notice.
    proc.send_json(&LocalSessionInput::RoomSteer {
        member_id: "m-coder".to_owned(),
        prompt: "Confirm cache eviction TTL is 60s".to_owned(),
        request_id: Some("u-steer-2".to_owned()),
        private: false,
    })
    .await;

    let fallback_frames = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-coder")
        .await;
    assert!(
        !fallback_frames.iter().any(|f| {
            f["type"] == "local_notice"
                && f["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("not currently running"))
        }),
        "idle RoomSteer must not emit 'not currently running' drop notice: {fallback_frames:?}"
    );
    let done2 = fallback_frames.last().unwrap();
    assert!(done2["error"].is_null(), "unexpected fallback error: {done2}");
    assert_eq!(
        done2["final_text"].as_str(),
        Some("IDLE_FALLBACK_STEER_REPLY"),
        "expected idle fallback steer to produce real reply: {done2}"
    );

    proc.send_json(&LocalSessionInput::RoomClose).await;
    let _ = proc.read_until(|f| f["type"] == "local_done").await;
    let _ = proc.finish_and_assert_ok().await;

    let coder_events =
        std::fs::read_to_string(ws.session().join("members/m-coder/events.jsonl")).unwrap();
    assert!(
        coder_events.contains("EARLY_SPAWN_STEER_NOTE"),
        "member event log must preserve early startup steer: {coder_events}"
    );
    assert!(
        coder_events.contains("Only change the cache layer, do not touch login"),
        "member event log must record mid-flight steering prompt: {coder_events}"
    );
    assert!(
        coder_events.contains("Confirm cache eviction TTL is 60s"),
        "member event log must record idle-fallback steer prompt: {coder_events}"
    );
}

#[tokio::test]
async fn room_lead_can_inspect_compact_rewrite_clear_and_open_new_session_for_member() {
    let ws = RoomWorkspace::new("lead-member-memory");
    let script = ws.write_script(
        "mock_mem.json",
        vec![
            // 1. Worker @coder builds initial memory across 2 turns.
            mock_response("coder", "CODER_TURN_1: analyzed legacy module A", Vec::new()),
            mock_response("coder", "CODER_TURN_2: hit noisy dead-end B", Vec::new()),
            // 2. Lead exercises all 5 actions + self-protection guard in one coordinated sequence:
            //    inspect -> self-guard check -> rewrite -> compact -> clear -> new_session(seeded)
            //    -> spawn_subagent(@coder) -> wait_subagent -> final summary.
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "mem-inspect",
                    "name": "manage_room_member_memory",
                    "arguments": {
                        "member": "coder",
                        "action": "inspect"
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "mem-self-guard",
                    "name": "manage_room_member_memory",
                    "arguments": {
                        "member": "lead",
                        "action": "clear"
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "mem-rewrite",
                    "name": "manage_room_member_memory",
                    "arguments": {
                        "member": "coder",
                        "action": "rewrite",
                        "memory": "CURATED_MEMORY_V1: skip dead-end B, focus on cache TTL."
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "mem-compact",
                    "name": "manage_room_member_memory",
                    "arguments": {
                        "member": "coder",
                        "action": "compact",
                        "memory": "COMPACTED_SUMMARY_V2: cache TTL verified.",
                        "keep_recent": 0
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "mem-clear",
                    "name": "manage_room_member_memory",
                    "arguments": {
                        "member": "coder",
                        "action": "clear"
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "mem-new-session",
                    "name": "manage_room_member_memory",
                    "arguments": {
                        "member": "coder",
                        "action": "new_session",
                        "memory": "FRESH_SESSION_BRIEF: phase 2 clean slate."
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "call-spawn-fresh",
                    "name": "spawn_subagent",
                    "arguments": {
                        "roster_role": "coder",
                        "background": true,
                        "isolation": "shared",
                        "task": "Execute phase 2 check"
                    }
                })],
            ),
            mock_response(
                "lead",
                "",
                vec![json!({
                    "call_id": "call-wait-fresh",
                    "name": "wait_subagent",
                    "arguments": {
                        "wait_any": true,
                        "timeout_secs": 10
                    }
                })],
            ),
            mock_response(
                "lead",
                "LEAD_MEMORY_OPS_COMPLETE",
                Vec::new(),
            ),
            // 3. @coder executes phase 2 inside its brand-new session!
            mock_response("coder", "CODER_FRESH_SESSION_OK", Vec::new()),
        ],
    );

    let mut proc = RoomProcess::spawn(&ws, &script, 0).await;
    proc.send_json(&LocalSessionStart {
        work_mode: LocalWorkMode::Act,
        previous_scenario: None,
        action: LocalSessionAction::RoomSession {
            members: vec![
                member_spec("m-lead", "lead", true),
                member_spec("m-coder", "coder", false),
            ],
            default_target_member_id: Some("m-lead".to_owned()),
        },
    })
    .await;

    let ready = proc.next_frame().await.expect("RoomReady");
    assert_eq!(ready["type"], "room_ready");

    // Seed 2 turns on @coder first so it has active history + warm Native runtime.
    for (req_id, prompt) in [
        ("u-seed-1", "Analyze legacy module A"),
        ("u-seed-2", "Investigate branch B"),
    ] {
        proc.send_json(&LocalSessionInput::RoomSend {
            request_id: req_id.to_owned(),
            prompt: prompt.to_owned(),
            target_member_ids: vec!["m-coder".to_owned()],
            isolation: RoomTaskIsolation::Shared,
            task_label: None,
            private: false,
        })
        .await;
        let done = proc
            .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-coder")
            .await;
        assert!(done.last().unwrap()["error"].is_null());
    }

    // Now invoke Lead to run inspect -> self-guard -> rewrite -> compact -> clear -> new_session -> delegate.
    proc.send_json(&LocalSessionInput::RoomSend {
        request_id: "u-lead-mem".to_owned(),
        prompt: "Inspect and refresh @coder memory before phase 2".to_owned(),
        target_member_ids: vec!["m-lead".to_owned()],
        isolation: RoomTaskIsolation::Shared,
        task_label: None,
        private: false,
    })
    .await;

    let lead_frames = proc
        .read_until(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-lead")
        .await;
    let lead_done = lead_frames.last().unwrap();
    assert!(lead_done["error"].is_null(), "lead error: {lead_done}");
    assert_eq!(
        lead_done["final_text"].as_str(),
        Some("LEAD_MEMORY_OPS_COMPLETE")
    );

    // Check every tool result emitted on Lead's stream!
    let tool_results: std::collections::HashMap<String, (bool, String)> = lead_frames
        .iter()
        .filter(|f| {
            f["type"] == "room_member_stream"
                && f["member_id"] == "m-lead"
                && f["payload"]["type"] == "tool_result"
        })
        .map(|f| {
            let p = &f["payload"];
            (
                p["call_id"].as_str().unwrap_or("").to_owned(),
                (
                    p["is_error"].as_bool().unwrap_or(false),
                    p["output"].as_str().unwrap_or("").to_owned(),
                ),
            )
        })
        .collect();

    // 1. Inspect returned real message count >= 4 from the 2 seed turns.
    let (inspect_err, inspect_out) = tool_results.get("mem-inspect").expect("mem-inspect result");
    assert!(!inspect_err, "inspect failed: {inspect_out}");
    let inspect_json: Value = serde_json::from_str(inspect_out).expect("inspect json");
    assert!(
        inspect_json["before_messages"].as_u64().unwrap_or(0) >= 4,
        "expected >=4 messages in coder history: {inspect_json}"
    );

    // 2. Self-guard rejected Lead targeting itself without deadlocking!
    let (self_err, self_out) = tool_results
        .get("mem-self-guard")
        .expect("mem-self-guard result");
    assert!(self_err, "lead targeting itself must error: {self_out}");
    assert!(self_out.contains("lead member cannot manage its own memory"));

    // 3. Rewrite succeeded with curated summary & checkpoint id.
    let (rw_err, rw_out) = tool_results.get("mem-rewrite").expect("mem-rewrite result");
    assert!(!rw_err, "rewrite failed: {rw_out}");
    let rw_json: Value = serde_json::from_str(rw_out).expect("rewrite json");
    assert_eq!(rw_json["applied"], true);
    assert_eq!(rw_json["after_messages"], 1);
    assert!(rw_json["checkpoint_event_id"].as_str().is_some());

    // 4. Compact succeeded with custom summary.
    let (cmp_err, cmp_out) = tool_results.get("mem-compact").expect("mem-compact result");
    assert!(!cmp_err, "compact failed: {cmp_out}");
    let cmp_json: Value = serde_json::from_str(cmp_out).expect("compact json");
    assert_eq!(cmp_json["applied"], true);
    assert_eq!(cmp_json["after_messages"], 1);

    // 5. Clear emptied active context (after_messages == 0) while shutting down warm runtime.
    let (clr_err, clr_out) = tool_results.get("mem-clear").expect("mem-clear result");
    assert!(!clr_err, "clear failed: {clr_out}");
    let clr_json: Value = serde_json::from_str(clr_out).expect("clear json");
    assert_eq!(clr_json["applied"], true);
    assert_eq!(clr_json["after_messages"], 0);
    assert_eq!(clr_json["runtime_active"], false);

    // 6. NewSession archived the old member dir and created a fresh seeded session.
    let (ns_err, ns_out) = tool_results
        .get("mem-new-session")
        .expect("mem-new-session result");
    assert!(!ns_err, "new_session failed: {ns_out}");
    let ns_json: Value = serde_json::from_str(ns_out).expect("new_session json");
    assert_eq!(ns_json["applied"], true);
    assert_eq!(ns_json["after_messages"], 1);
    let archived_path = ns_json["archived_session_dir"]
        .as_str()
        .expect("archived_session_dir must be populated");
    assert!(
        std::path::Path::new(archived_path)
            .join("events.jsonl")
            .is_file(),
        "archived old session log must exist at {archived_path}"
    );

    // 7. Subsequent delegation to @coder ran cleanly on the freshly spawned Native runtime!
    //    (Because `new_session` shuts down the old runtime and spawns a fresh controller, its
    //    per-controller MockLlmProvider cursor starts fresh from turn 0 for role "coder".)
    let fresh_coder_done = lead_frames
        .iter()
        .find(|f| f["type"] == "room_member_turn_finished" && f["member_id"] == "m-coder")
        .expect("expected @coder fresh-session delegated turn_finished frame");
    assert!(
        fresh_coder_done["error"].is_null(),
        "unexpected error on fresh-session @coder turn: {fresh_coder_done}"
    );
    assert!(
        !fresh_coder_done["final_text"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "expected non-empty reply from fresh-session @coder: {fresh_coder_done}"
    );

    proc.send_json(&LocalSessionInput::RoomClose).await;
    let _ = proc.read_until(|f| f["type"] == "local_done").await;
    let stderr = proc.finish_and_assert_ok().await;
    assert!(
        !stderr.contains("prefix_mutation"),
        "unexpected prefix mutation: {stderr}"
    );

    // 8. Verify archived session preserved pre-reset history + rewrite/compact checkpoints, while
    //    fresh `members/m-coder/events.jsonl` has ONLY the new session seed + phase 2 task and
    //    ZERO leaked prompts/replies from the archived pre-reset session!
    let archived_log =
        std::fs::read_to_string(std::path::Path::new(archived_path).join("events.jsonl")).unwrap();
    assert!(
        archived_log.contains("Analyze legacy module A")
            && archived_log.contains("CURATED_MEMORY_V1")
            && archived_log.contains("COMPACTED_SUMMARY_V2"),
        "archived log must retain pre-reset history & checkpoints: {archived_log}"
    );
    let fresh_log =
        std::fs::read_to_string(ws.session().join("members/m-coder/events.jsonl")).unwrap();
    assert!(
        fresh_log.contains("FRESH_SESSION_BRIEF: phase 2 clean slate."),
        "fresh session log must contain seed briefing: {fresh_log}"
    );
    assert!(
        fresh_log.contains("Execute phase 2 check"),
        "fresh session log must contain phase 2 delegated task: {fresh_log}"
    );
    assert!(
        !fresh_log.contains("Analyze legacy module A")
            && !fresh_log.contains("Investigate branch B")
            && !fresh_log.contains("CURATED_MEMORY_V1")
            && !fresh_log.contains("CODER_TURN_2"),
        "fresh session log must not retain old archived turns or replayed old room delta: {fresh_log}"
    );
}
