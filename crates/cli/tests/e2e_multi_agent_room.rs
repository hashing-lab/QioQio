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
