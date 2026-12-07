//! Red-team regression suite: event ledger corruption recovery + M04 epistemic blackboard.
//!
//! Part 1 drives `JsonlTreeEventLog` through every corrupt-on-disk shape (truncated multibyte
//! tails, empty files, missing / corrupt / forked `.head`, mid-file corruption, cycles) and
//! checks it either recovers to the last durable event or fails closed without touching the file.
//! Part 2 forges evidence against the M04 ledger (missing ids, failed tool events, re-open
//! tricks). Intent-claim races over all three stores live in `redteam_blackboard_stores.rs`.
//! All vectors below are currently defended; known-open defects live in `redteam_confirmed_bugs.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_core::{
    AgentId, BlackboardStore, CoreError, EventEnvelope, EventId, EventLog,
    EventPayload, ExecutorKind, InMemoryBlackboardStore, InMemoryEventLog,
    JsonlTreeEventLog, ToolCallId, ToolOutput,
};
use qioqio_plugins::m04_state_blackboard::{
    AttemptStatus, AttemptWriteRequest, BlackboardLedgerOptions, BlackboardPluginConfig,
    DeliverableStatus, DeliverableWriteRequest, EvidenceGrade, InputScope, StateBlackboardPlugin,
    check_attempt_gate, load_attempts, load_deliverables, verify_evidence_event,
};
use serde_json::json;
use tempfile::TempDir;

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

fn agent() -> AgentId {
    AgentId::from_string("worker")
}

fn user_event(parent: Option<EventId>, text: &str) -> EventEnvelope {
    EventEnvelope::new(
        parent,
        agent(),
        ExecutorKind::Native,
        EventPayload::UserInput { content: text.to_owned(), metadata: Default::default() },
    )
}

async fn seed(path: &Path, texts: &[&str]) -> Vec<EventEnvelope> {
    let log = JsonlTreeEventLog::open(path).unwrap();
    let mut parent = None;
    let mut out = Vec::new();
    for text in texts {
        let ev = user_event(parent, text);
        parent = Some(ev.id.clone());
        log.append(ev.clone()).await.unwrap();
        out.push(ev);
    }
    out
}

async fn tree(log: &JsonlTreeEventLog, tip: &EventId) -> Vec<String> {
    log.lineage(tip)
        .await
        .unwrap()
        .iter()
        .map(|e| match &e.payload {
            EventPayload::UserInput { content, .. } => content.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

fn sidecar(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".head");
    PathBuf::from(s)
}

fn set_sidecar(path: &Path, body: &str) {
    std::fs::write(sidecar(path), body).unwrap();
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Part 1: event ledger corruption
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn eventlog_recovers_from_every_truncation_of_a_multibyte_tail_and_keeps_appending() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("events.jsonl");
    let events = seed(&path, &["first", "second", "状态：✅ 全部通过 👨‍👩‍👧‍👦"]).await;
    let durable = std::fs::read(&path).unwrap();
    let durable_head = std::fs::read(sidecar(&path)).unwrap();
    let tail = String::from_utf8(durable.clone()).unwrap();
    let tail_line = tail.lines().last().unwrap().to_owned();
    let head_id = events.last().unwrap().id.clone();

    // Cut the next (crash-interrupted) record at every offset, including inside 3/4-byte chars.
    let next = serde_json::to_string(&user_event(Some(head_id.clone()), "中断 👩‍💻 记录")).unwrap();
    let next = next.into_bytes();
    // (The full-length cut is a *complete* record without a newline: covered separately.)
    for cut in 1..next.len() {
        let mut bytes = durable.clone();
        bytes.extend_from_slice(&next[..cut.min(next.len())]);
        std::fs::write(&path, &bytes).unwrap();
        std::fs::write(sidecar(&path), &durable_head).unwrap();
        let log = JsonlTreeEventLog::open(&path).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        let all = log.all_events().await.unwrap();
        assert_eq!(all.len(), 3, "cut {cut}: recovered event count");
        assert_eq!(log.head().await.unwrap(), Some(head_id.clone()), "cut {cut}: head");
        assert_eq!(std::fs::read(&path).unwrap(), durable, "cut {cut}: partial tail is trimmed exactly");
        // Appending after recovery yields a clean, fully parseable file.
        let extra = user_event(Some(head_id.clone()), "after-recovery");
        log.append(extra.clone()).await.unwrap_or_else(|e| panic!("cut {cut}: append {e}"));
        let text = String::from_utf8(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(text.lines().filter(|l| !l.trim().is_empty()).count(), 4, "cut {cut}");
        assert!(!text.contains('\u{FFFD}'), "cut {cut}: replacement char left on disk");
        let reopened = JsonlTreeEventLog::open(&path).unwrap();
        assert_eq!(reopened.all_events().await.unwrap().len(), 4);
        assert_eq!(reopened.head().await.unwrap(), Some(extra.id.clone()));
        assert_eq!(tree(&reopened, &extra.id).await.len(), 4);
    }
    assert!(tail_line.contains("👨‍👩‍👧‍👦"));
}

#[tokio::test]
async fn eventlog_empty_whitespace_only_and_complete_tail_without_newline_open_cleanly() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("events.jsonl");

    // Missing file: created on first append.
    let log = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(log.head().await.unwrap(), None);
    assert!(log.all_events().await.unwrap().is_empty());
    let root = user_event(None, "root");
    log.append(root.clone()).await.unwrap();

    // Empty file.
    let empty = tmp.path().join("empty.jsonl");
    std::fs::write(&empty, b"").unwrap();
    let log = JsonlTreeEventLog::open(&empty).unwrap();
    assert_eq!(log.head().await.unwrap(), None);
    assert!(log.children(None).await.unwrap().is_empty());
    log.append(root.clone()).await.unwrap();
    assert_eq!(JsonlTreeEventLog::open(&empty).unwrap().all_events().await.unwrap().len(), 1);

    // Whitespace-only file (blank lines, spaces, tabs, CR).
    let blank = tmp.path().join("blank.jsonl");
    std::fs::write(&blank, b"\n\n   \n\t\r\n\n").unwrap();
    let log = JsonlTreeEventLog::open(&blank).unwrap();
    assert_eq!(log.head().await.unwrap(), None);
    log.append(root.clone()).await.unwrap();
    let reopened = JsonlTreeEventLog::open(&blank).unwrap();
    assert_eq!(reopened.all_events().await.unwrap().len(), 1);
    assert_eq!(reopened.head().await.unwrap(), Some(root.id.clone()));

    // Complete JSON record without the trailing newline (crash between write and newline).
    let nonl = tmp.path().join("nonl.jsonl");
    let a = user_event(None, "a");
    let b = user_event(Some(a.id.clone()), "b");
    let mut bytes = serde_json::to_vec(&a).unwrap();
    bytes.push(b'\n');
    bytes.extend(serde_json::to_vec(&b).unwrap());
    std::fs::write(&nonl, &bytes).unwrap();
    let log = JsonlTreeEventLog::open(&nonl).unwrap();
    assert_eq!(log.all_events().await.unwrap().len(), 2);
    let c = user_event(Some(b.id.clone()), "c");
    log.append(c.clone()).await.unwrap();
    let text = String::from_utf8(std::fs::read(&nonl).unwrap()).unwrap();
    assert_eq!(text.lines().filter(|l| !l.trim().is_empty()).count(), 3);
    assert_eq!(tree(&log, &c.id).await, vec!["a", "b", "c"]);
    // Trailing newline at EOF + append stays clean.
    let d = user_event(Some(c.id.clone()), "d");
    log.append(d.clone()).await.unwrap();
    assert_eq!(tree(&JsonlTreeEventLog::open(&nonl).unwrap(), &d.id).await.len(), 4);
}

#[tokio::test]
async fn eventlog_head_sidecar_missing_corrupt_null_and_forked_tip_recovery() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("events.jsonl");
    let events = seed(&path, &["e1", "e2", "e3"]).await;
    let durable_log = std::fs::read(&path).unwrap();
    let (e1, e2, e3) = (&events[0].id, &events[1].id, &events[2].id);

    // (a) Sidecar points at an id that does not exist: fail closed without adopting tail or rewriting log.
    set_sidecar(&path, &format!("{{\"head\":\"{}\"}}", EventId::new()));
    assert!(
        matches!(JsonlTreeEventLog::open(&path), Err(CoreError::EventLog(_))),
        "dangling head sidecar must fail closed"
    );
    assert_eq!(std::fs::read(&path).unwrap(), durable_log);

    // (b) Corrupt / truncated / non-JSON sidecar: fail closed without touching the log.
    for junk in ["", "{", "not json", "{\"head\":", "[]", "{\"head\":42}", "\u{fffd}\u{fffd}"] {
        set_sidecar(&path, junk);
        assert!(
            matches!(JsonlTreeEventLog::open(&path), Err(CoreError::EventLog(_))),
            "corrupt head sidecar {junk:?} must fail closed"
        );
        assert_eq!(std::fs::read(&path).unwrap(), durable_log, "{junk:?}");
    }
    // (c) Explicit null head = lineage root, even though events exist.
    set_sidecar(&path, "{\"head\":null}");
    let log = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(log.head().await.unwrap(), None);
    assert_eq!(log.all_events().await.unwrap().len(), 3, "events are not lost by a null head");
    // (d) Missing sidecar on a valid linear legacy chain recovers the linear tip.
    std::fs::remove_file(sidecar(&path)).unwrap();
    assert_eq!(JsonlTreeEventLog::open(&path).unwrap().head().await.unwrap(), Some(e3.clone()));

    // (e) Sidecar names an existing event on another branch: that branch becomes the tip.
    set_sidecar(&path, &format!("{{\"head\":\"{e2}\"}}"));
    let log = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(log.head().await.unwrap(), Some(e2.clone()));
    let e4 = user_event(Some(e2.clone()), "e4");
    log.append(e4.clone()).await.unwrap();
    assert_eq!(tree(&log, &e4.id).await, vec!["e1", "e2", "e4"], "e3 stays on its own branch");
    assert_eq!(tree(&log, e3).await, vec!["e1", "e2", "e3"]);
    let mut kids = log.children(Some(e2)).await.unwrap();
    kids.sort();
    let mut want = vec![e3.clone(), e4.id.clone()];
    want.sort();
    assert_eq!(kids, want);
    assert_eq!(log.children(None).await.unwrap(), vec![e1.clone()]);
    let reopened = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(reopened.head().await.unwrap(), Some(e4.id.clone()), "append persists the new tip");
    assert_eq!(reopened.all_events().await.unwrap().len(), 4);

    // Missing sidecar on a forked/branched tree must fail closed instead of guessing a branch tip.
    let saved_fork_head = std::fs::read(sidecar(&path)).unwrap();
    std::fs::remove_file(sidecar(&path)).unwrap();
    assert!(
        matches!(JsonlTreeEventLog::open(&path), Err(CoreError::EventLog(_))),
        "missing sidecar on branched tree must fail closed"
    );
    std::fs::write(sidecar(&path), &saved_fork_head).unwrap();
    let reopened = JsonlTreeEventLog::open(&path).unwrap();

    // (f) `set_head` validates ids; None rewinds to the root; rollback then re-extends.
    assert!(matches!(
        reopened.set_head(Some(EventId::new())).await,
        Err(CoreError::NotFound(_))
    ));
    reopened.set_head(Some(e1.clone())).await.unwrap();
    assert_eq!(reopened.head().await.unwrap(), Some(e1.clone()));
    reopened.set_head(None).await.unwrap();
    assert_eq!(JsonlTreeEventLog::open(&path).unwrap().head().await.unwrap(), None);
    reopened.set_head(Some(e3.clone())).await.unwrap();
    let e5 = user_event(Some(e3.clone()), "e5");
    reopened.append(e5.clone()).await.unwrap();
    assert_eq!(tree(&reopened, &e5.id).await, vec!["e1", "e2", "e3", "e5"]);
}

#[tokio::test]
async fn eventlog_fail_closed_on_mid_file_corruption_without_touching_the_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("events.jsonl");
    let events = seed(&path, &["e1", "e2", "e3"]).await;
    let good = std::fs::read(&path).unwrap();
    let good_lines = lines(&path);

    // Corrupt the *middle* record: refuse to open, do not rewrite anything.
    let mut mid = good_lines.clone();
    mid[1] = "{\"type\":\"user_input\",\"content\":\"broken\",".to_owned();
    let bytes = mid.join("\n").into_bytes();
    std::fs::write(&path, &bytes).unwrap();
    let err = match JsonlTreeEventLog::open(&path) {
        Err(e) => e,
        Ok(_) => panic!("mid-file corruption must fail closed"),
    };
    assert!(matches!(err, CoreError::EventLog(_)), "{err:?}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "failed open must not rewrite the log");

    // Non-UTF8 bytes in a middle record.
    let mut bytes = good.clone();
    bytes.extend_from_slice(b"\xff\xfe garbage\n");
    bytes.extend_from_slice(&good);
    std::fs::write(&path, &bytes).unwrap();
    assert!(JsonlTreeEventLog::open(&path).is_err());

    // Duplicate event id (replay/double-append): refuse rather than silently aliasing.
    std::fs::write(&path, &good).unwrap();
    let mut dup = good_lines.clone();
    dup.push(good_lines[0].clone());
    std::fs::write(&path, dup.join("\n").into_bytes()).unwrap();
    let err = match JsonlTreeEventLog::open(&path) {
        Err(e) => e,
        Ok(_) => panic!("duplicate id must fail closed"),
    };
    assert!(err.to_string().contains("duplicate event id"), "{err}");

    // Append-time validation: duplicate id, self-parent, missing parent.
    std::fs::write(&path, &good).unwrap();
    let log = JsonlTreeEventLog::open(&path).unwrap();
    let dup = events[0].clone();
    assert!(matches!(log.append(dup).await, Err(CoreError::Conflict(_))));
    let mut self_parent = user_event(None, "self");
    self_parent.parent_id = Some(self_parent.id.clone());
    assert!(matches!(log.append(self_parent).await, Err(CoreError::InvalidState(_))));
    let orphan = user_event(Some(EventId::new()), "orphan");
    assert!(matches!(log.append(orphan).await, Err(CoreError::NotFound(_))));
    assert_eq!(log.all_events().await.unwrap().len(), 3);
    assert_eq!(lines(&path), good_lines, "rejected appends write nothing");
    let _ = events;
}

#[tokio::test]
async fn eventlog_lineage_detects_cycles_and_missing_ancestors_in_a_hand_crafted_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("events.jsonl");
    let a_id = EventId::from_string("cycle-a");
    let b_id = EventId::from_string("cycle-b");
    let mut a = user_event(Some(b_id.clone()), "a");
    a.id = a_id.clone();
    let mut b = user_event(Some(a_id.clone()), "b");
    b.id = b_id.clone();
    let mut ghost = user_event(Some(EventId::from_string("ghost")), "ghost-child");
    ghost.id = EventId::from_string("ghost-child");
    let mut text = String::new();
    for ev in [&a, &b, &ghost] {
        text.push_str(&serde_json::to_string(ev).unwrap());
        text.push('\n');
    }
    std::fs::write(&path, &text).unwrap();
    let log = JsonlTreeEventLog::open(&path).unwrap();
    for tip in [&a_id, &b_id] {
        let err = log.lineage(tip).await.expect_err("cycle detected");
        assert!(matches!(err, CoreError::InvalidState(_)), "{err:?}");
        assert!(err.to_string().contains("cycle"), "{err}");
    }
    let err = log
        .lineage(&EventId::from_string("ghost-child"))
        .await
        .expect_err("missing ancestor detected");
    assert!(matches!(err, CoreError::NotFound(_)), "{err:?}");
    assert!(log.lineage(&EventId::from_string("never-existed")).await.is_err());
    // Appending below a ghost parent is refused; the cyclic file itself is still readable.
    let under_ghost = user_event(Some(EventId::from_string("ghost")), "x");
    assert!(matches!(log.append(under_ghost).await, Err(CoreError::NotFound(_))));
    assert_eq!(log.all_events().await.unwrap().len(), 3);
    let fresh = user_event(None, "fresh");
    log.append(fresh.clone()).await.unwrap();
    assert_eq!(tree(&log, &fresh.id).await, vec!["fresh"]);
}

#[tokio::test]
async fn eventlog_concurrent_appends_from_many_tasks_produce_a_consistent_tree() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("events.jsonl");
    let log = Arc::new(JsonlTreeEventLog::open(&path).unwrap());
    let root = user_event(None, "root");
    log.append(root.clone()).await.unwrap();
    let mut tasks = Vec::new();
    for t in 0..16 {
        let log = Arc::clone(&log);
        let start = log.head().await.unwrap();
        tasks.push(tokio::spawn(async move {
            let mut parent = start;
            for i in 0..8 {
                let ev = user_event(parent, &format!("t{t}-i{i} 👨‍👩‍👧‍👦"));
                log.append(ev.clone()).await.unwrap();
                parent = Some(ev.id.clone());
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let all = log.all_events().await.unwrap();
    assert_eq!(all.len(), 1 + 16 * 8);
    let ids: std::collections::BTreeSet<String> = all.iter().map(|e| e.id.as_str().to_owned()).collect();
    assert_eq!(ids.len(), all.len(), "ids are unique");
    let index: std::collections::BTreeSet<String> = ids.clone();
    for ev in &all {
        if let Some(p) = &ev.parent_id {
            assert!(index.contains(p.as_str()), "parent {} of {} must exist", p, ev.id);
        }
    }
    let on_disk = lines(&path);
    assert_eq!(on_disk.len(), all.len());
    for line in &on_disk {
        serde_json::from_str::<EventEnvelope>(line).unwrap_or_else(|e| panic!("bad line {e}"));
    }
    let head = log.head().await.unwrap().unwrap();
    assert!(tree(&log, &head).await.len() >= 2);
    let reopened = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(reopened.all_events().await.unwrap().len(), all.len());
    assert_eq!(reopened.head().await.unwrap(), Some(head));
    let roots = reopened.children(None).await.unwrap();
    assert!(roots.contains(&root.id), "exactly one root exists: {roots:?}");
    assert_eq!(roots.len(), 1);
}

// ---------------------------------------------------------------------------------------------
// Part 2: M04 epistemic blackboard
// ---------------------------------------------------------------------------------------------

fn m04() -> StateBlackboardPlugin {
    StateBlackboardPlugin::new(
        BlackboardPluginConfig::default(),
        Arc::new(InMemoryBlackboardStore::new()) as Arc<dyn BlackboardStore>,
    )
}

fn attempt(target: &str, vector: &str, grade: EvidenceGrade, scope: &InputScope, evidence: &str) -> AttemptWriteRequest {
    AttemptWriteRequest {
        id: None,
        target: target.to_owned(),
        vector: vector.to_owned(),
        input_scope: scope.clone(),
        requested_grade: grade,
        evidence_event_id: evidence.to_owned(),
        from_facts: Vec::new(),
        note: None,
        author: agent(),
    }
}

/// Appends a `ToolCall` + `ToolResult` pair and returns both event ids.
async fn tool_pair(log: &InMemoryEventLog, exit: Option<i64>, is_error: bool, timed_out: bool) -> (EventId, EventId) {
    let call_id = ToolCallId::from_string(format!("call-{}", EventId::new()));
    let call = EventEnvelope::new(
        None,
        agent(),
        ExecutorKind::Native,
        EventPayload::ToolCall { call_id: call_id.clone(), tool_name: "bash_pty".to_owned(), arguments: json!({"command": "cargo test 👨‍👩‍👧‍👦"}) },
    );
    log.append(call.clone()).await.unwrap();
    let mut out = if is_error { ToolOutput::err("FAILED") } else { ToolOutput::ok("ok") };
    if let Some(code) = exit {
        out = out.with_metadata("exit_code", json!(code));
    }
    if timed_out {
        out = out.with_metadata("timed_out", json!(true));
    }
    let res = EventEnvelope::new(
        Some(call.id.clone()),
        agent(),
        ExecutorKind::Native,
        EventPayload::ToolResult { call_id, tool_name: "bash_pty".to_owned(), output: out, duration_ms: 5 },
    );
    log.append(res.clone()).await.unwrap();
    (call.id, res.id)
}

#[tokio::test]
async fn evidence_verification_rejects_missing_ids_and_non_execution_payloads() {
    let log = InMemoryEventLog::new();
    let ui = user_event(None, "hello");
    log.append(ui.clone()).await.unwrap();
    for bad in ["", "   ", "\t\n", "no-such-event", "00000000-0000-0000-0000-000000000000", "'] DROP TABLE"] {
        assert!(verify_evidence_event(&log, bad).await.is_err(), "{bad:?}");
    }
    let err = verify_evidence_event(&log, ui.id.as_str()).await.expect_err("user input is not evidence");
    assert!(matches!(err, CoreError::Blackboard(_)), "{err:?}");
    let empty = InMemoryEventLog::new();
    assert!(verify_evidence_event(&empty, "x").await.is_err());

    let (call_ok, res_ok) = tool_pair(&log, Some(0), false, false).await;
    let snap = verify_evidence_event(&log, res_ok.as_str()).await.unwrap();
    assert!(!snap.should_downgrade && !snap.is_error && snap.exit_code == Some(0));
    assert_eq!(snap.command_snapshot.as_deref(), Some("cargo test 👨‍👩‍👧‍👦"));
    assert_eq!(snap.event_id, res_ok.as_str());
    let via_call = verify_evidence_event(&log, call_ok.as_str()).await.unwrap();
    assert!(!via_call.should_downgrade, "call event resolves its paired result");

    let passed = EventEnvelope::new(None, agent(), ExecutorKind::Native, EventPayload::VerificationResult {
        verifier: "m07".to_owned(), passed: true, summary: "ok".to_owned(), diagnostics: vec![],
    });
    log.append(passed.clone()).await.unwrap();
    assert!(!verify_evidence_event(&log, passed.id.as_str()).await.unwrap().should_downgrade);
    let failed = EventEnvelope::new(None, agent(), ExecutorKind::Native, EventPayload::VerificationResult {
        verifier: "m07".to_owned(), passed: false, summary: "boom".to_owned(), diagnostics: vec!["x".to_owned()],
    });
    log.append(failed.clone()).await.unwrap();
    let snap = verify_evidence_event(&log, failed.id.as_str()).await.unwrap();
    assert!(snap.should_downgrade && snap.is_error && snap.exit_code == Some(1));
}

#[tokio::test]
async fn failed_tool_events_cannot_be_claimed_as_hard_closed() {
    let log = InMemoryEventLog::new();
    let store = InMemoryBlackboardStore::new();
    let plugin = m04();
    let scope = InputScope::from_items(&["a.js", "b.js"], "two files");

    let failing = [
        tool_pair(&log, Some(1), false, false).await,
        tool_pair(&log, Some(101), false, false).await,
        tool_pair(&log, None, true, false).await,
        tool_pair(&log, Some(0), true, false).await,
        tool_pair(&log, Some(0), false, true).await,
        tool_pair(&log, Some(-9), false, false).await,
    ];
    for (_, res_id) in &failing {
        let out = plugin
            .record_attempt(&store, &log, attempt("target.io", "sqli", EvidenceGrade::HardClosed, &scope, res_id.as_str()))
            .await
            .unwrap();
        assert!(out.recorded, "{}", out.block_reason.unwrap_or_default());
        assert!(out.downgraded_to_env_error, "{res_id}");
        assert_eq!(out.record.grade, EvidenceGrade::EnvError, "{res_id}");
        assert_eq!(out.record.evidence_event_id, res_id.as_str());
    }
    // A `ToolCall` whose result failed, and a call with no result at all, downgrade too.
    let (call_failed, _) = failing[0].clone();
    let out = plugin
        .record_attempt(&store, &log, attempt("t2", "v2", EvidenceGrade::HardClosed, &scope, call_failed.as_str()))
        .await
        .unwrap();
    assert_eq!(out.record.grade, EvidenceGrade::EnvError);
    let dangling_call = EventEnvelope::new(None, agent(), ExecutorKind::Native, EventPayload::ToolCall {
        call_id: ToolCallId::from_string("never-answered"), tool_name: "bash_pty".to_owned(), arguments: json!({"command": "sleep 9"}),
    });
    log.append(dangling_call.clone()).await.unwrap();
    let out = plugin
        .record_attempt(&store, &log, attempt("t3", "v3", EvidenceGrade::HardClosed, &scope, dangling_call.id.as_str()))
        .await
        .unwrap();
    assert!(out.downgraded_to_env_error && out.record.grade == EvidenceGrade::EnvError);

    // Nonexistent evidence is refused outright (never silently recorded).
    assert!(plugin
        .record_attempt(&store, &log, attempt("t4", "v4", EvidenceGrade::HardClosed, &scope, "ghost-event"))
        .await
        .is_err());
    assert!(load_attempts(&store).await.unwrap().iter().all(|a| a.target != "t4"));

    // A genuinely successful command keeps the requested grade.
    let (_, ok) = tool_pair(&log, Some(0), false, false).await;
    let out = plugin
        .record_attempt(&store, &log, attempt("target.io", "sqli", EvidenceGrade::HardClosed, &scope, ok.as_str()))
        .await
        .unwrap();
    assert!(out.recorded && !out.downgraded_to_env_error);
    assert_eq!(out.record.grade, EvidenceGrade::HardClosed);
    assert_eq!(out.record.status, AttemptStatus::Active);

    // The plugin-level gate now refuses any further attempt on that (target, vector).
    let other = InputScope::from_items(&["other.js"], "changed scope");
    let gate = plugin.check_attempt_allowed(&store, "target.io", "sqli", other.hash.as_str()).await.unwrap();
    assert!(!gate.allowed && gate.blocking_grade == Some(EvidenceGrade::HardClosed));
}

#[tokio::test]
async fn attempt_gate_blocks_dedupes_and_reopens_exactly() {
    let store = InMemoryBlackboardStore::new();
    let log = InMemoryEventLog::new();
    let plugin = m04();
    let (_, ok) = tool_pair(&log, Some(0), false, false).await;
    let s1 = InputScope::from_items(&["a.js", "b.js"], "s1");
    let s2 = InputScope::from_items(&["a.js", "b.js", "c.js"], "s2");
    let gate = |t: &str, v: &str, h: &str| {
        let store = &store;
        let (t, v, h) = (t.to_owned(), v.to_owned(), h.to_owned());
        async move { check_attempt_gate(store, &t, &v, &h).await.unwrap() }
    };

    // Phase A: EnvError never blocks; ScopedTried dedups only on an identical scope hash.
    for _ in 0..3 {
        plugin
            .record_attempt(&store, &log, attempt("srv", "xss", EvidenceGrade::EnvError, &s1, ok.as_str()))
            .await
            .unwrap();
    }
    assert!(load_attempts(&store).await.unwrap().len() == 1, "same tuple+scope collapses to one record");
    assert!(gate("srv", "xss", s1.hash.as_str()).await.allowed);
    let first = plugin
        .record_attempt(&store, &log, attempt("srv", "xss", EvidenceGrade::ScopedTried, &s1, ok.as_str()))
        .await
        .unwrap();
    assert!(first.recorded);
    let dup = plugin
        .record_attempt(&store, &log, attempt("srv", "xss", EvidenceGrade::ScopedTried, &s1, ok.as_str()))
        .await
        .unwrap();
    assert!(!dup.recorded && dup.deduplicated_or_blocked);
    assert!(dup.block_reason.as_deref().is_some_and(|r| r.contains("identical input_scope hash")));
    assert!(!gate("srv", "xss", s1.hash.as_str()).await.allowed);
    assert!(gate("srv", "xss", s2.hash.as_str()).await.allowed, "new scope = new intelligence");
    let widened = plugin
        .record_attempt(&store, &log, attempt("srv", "xss", EvidenceGrade::ScopedTried, &s2, ok.as_str()))
        .await
        .unwrap();
    assert!(widened.recorded);
    // Target / vector matching is exact: neighbours are different problems.
    assert!(gate("SRV", "xss", s1.hash.as_str()).await.allowed);
    assert!(gate("srv", "XSS", s1.hash.as_str()).await.allowed);
    assert!(gate("srv ", "xss", s1.hash.as_str()).await.allowed);

    // Phase B: a new fact about the target reopens every Active ScopedTried attempt.
    let fact = plugin
        .record_fact(&store, "fact/srv/intel", Some("srv"), json!({"finding": "new parameter"}), vec![], agent())
        .await
        .unwrap();
    assert_eq!(fact.reopened_attempt_ids.len(), 2);
    for rec in load_attempts(&store).await.unwrap() {
        if rec.grade == EvidenceGrade::ScopedTried {
            assert_eq!(rec.status, AttemptStatus::ReopenCandidate, "{}", rec.id);
            assert_eq!(rec.reopened_by_fact.as_deref(), Some("fact/srv/intel"));
        }
    }
    // Reopened attempts no longer deduplicate: the identical-scope attempt is allowed again.
    let again = plugin
        .record_attempt(&store, &log, attempt("srv", "xss", EvidenceGrade::ScopedTried, &s1, ok.as_str()))
        .await
        .unwrap();
    assert!(again.recorded);
    // A fact for another target changes nothing here.
    plugin
        .record_fact(&store, "fact/other", Some("other"), json!({}), vec![], agent())
        .await
        .unwrap();
    assert!(!gate("srv", "xss", s1.hash.as_str()).await.allowed, "the re-recorded attempt is Active again");

    // Phase C: HardClosed closes the (target, vector) for every scope and is never reopened.
    let hard = plugin
        .record_attempt(&store, &log, attempt("srv", "xss", EvidenceGrade::HardClosed, &s2, ok.as_str()))
        .await
        .unwrap();
    assert!(hard.recorded && hard.record.grade == EvidenceGrade::HardClosed);
    for hash in [s1.hash.as_str(), s2.hash.as_str(), "unrelated"] {
        let d = gate("srv", "xss", hash).await;
        assert!(!d.allowed && d.blocking_grade == Some(EvidenceGrade::HardClosed), "{hash}");
    }
    let second_hard = plugin
        .record_attempt(&store, &log, attempt("srv", "xss", EvidenceGrade::HardClosed, &s1, ok.as_str()))
        .await
        .unwrap();
    assert!(!second_hard.recorded && second_hard.deduplicated_or_blocked);
    plugin
        .record_fact(&store, "fact/srv/more", Some("srv"), json!({}), vec![], agent())
        .await
        .unwrap();
    assert!(!gate("srv", "xss", s1.hash.as_str()).await.allowed, "HardClosed survives new facts");

    // Blank target / vector / key are refused.
    assert!(plugin.record_attempt(&store, &log, attempt("  ", "xss", EvidenceGrade::ScopedTried, &s1, ok.as_str())).await.is_err());
    assert!(plugin.record_attempt(&store, &log, attempt("srv", " ", EvidenceGrade::ScopedTried, &s1, ok.as_str())).await.is_err());
    assert!(plugin.record_fact(&store, "   ", None, json!(1), vec![], agent()).await.is_err());

    // `enforce_evidence_events = false` is an explicit operator opt-out that skips verification.
    let lax = StateBlackboardPlugin::new(
        BlackboardPluginConfig::default(),
        Arc::new(InMemoryBlackboardStore::new()) as Arc<dyn BlackboardStore>,
    )
    .with_ledger_options(BlackboardLedgerOptions::default().with_enforce_evidence_events(false));
    let lax_store = InMemoryBlackboardStore::new();
    let out = lax
        .record_attempt(&lax_store, &log, attempt("t", "v", EvidenceGrade::HardClosed, &s1, "not-a-real-event"))
        .await
        .unwrap();
    assert!(out.recorded && out.record.grade == EvidenceGrade::HardClosed);
}

#[tokio::test]
async fn deliverables_require_real_passing_evidence_to_become_verified() {
    let store = InMemoryBlackboardStore::new();
    let log = InMemoryEventLog::new();
    let plugin = m04();
    let req = DeliverableWriteRequest {
        id: None,
        name: "report.md".to_owned(),
        kind: "report".to_owned(),
        value: "# Findings 👨‍👩‍👧‍👦".to_owned(),
        evidence_event_id: Some("pending-evidence".to_owned()),
        from_facts: vec!["fact/1".to_owned()],
        author: agent(),
    };
    let (rec, dedup) = plugin.record_deliverable(&store, req.clone()).await.unwrap();
    assert_eq!(rec.status, DeliverableStatus::Pending);
    assert!(!dedup);
    let (again, dedup) = plugin.record_deliverable(&store, req).await.unwrap();
    assert!(dedup && again.id == rec.id, "same value dedups");
    assert_eq!(load_deliverables(&store).await.unwrap().len(), 1);

    assert!(plugin.verify_deliverable_with_event(&store, &log, &rec.id, "ghost").await.is_err());
    assert_eq!(load_deliverables(&store).await.unwrap()[0].status, DeliverableStatus::Pending);
    let (_, failed) = tool_pair(&log, Some(1), false, false).await;
    let out = plugin.verify_deliverable_with_event(&store, &log, &rec.id, failed.as_str()).await.unwrap();
    assert_eq!(out.status, DeliverableStatus::Rejected);
    assert!(out.verified_at.is_none());
    let (_, ok) = tool_pair(&log, Some(0), false, false).await;
    let out = plugin.verify_deliverable_with_event(&store, &log, &rec.id, ok.as_str()).await.unwrap();
    assert_eq!(out.status, DeliverableStatus::Verified);
    assert!(out.verified_at.is_some() && out.evidence_event_id.as_deref() == Some(ok.as_str()));
    assert!(plugin.verify_deliverable_with_event(&store, &log, "no-such-deliverable", ok.as_str()).await.is_err());
    let snap = qioqio_plugins::m04_state_blackboard::build_blackboard_snapshot(&store).await.unwrap();
    assert!(snap.nodes.iter().any(|n| n.node_type == "deliverable" && n.status.as_deref() == Some("verified")));
}
