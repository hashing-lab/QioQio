use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};

use qioqio_core::{AgentId, EventPayload, SessionId};
use qioqio_plugins::m10_safety_guard::AskUserRequest;
use rustyline::error::ReadlineError;
use serde_json::json;

use super::tests::{TempDirGuard, load_local_test_profile, write_mock_script};
use crate::interactive::controller::{ControllerConfig, InteractiveSessionController};
use crate::interactive::plain::{
    HitlReadOutcome, PlainInputDriver, PlainLineReader, complete_slash_candidates,
    parse_approval_response, parse_ask_user_response, run_plain_with_driver,
};

type SharedStringList = Arc<Mutex<Vec<String>>>;

struct ScriptedPlainReader {
    responses: VecDeque<rustyline::Result<String>>,
    recorded_prompts: SharedStringList,
    history: SharedStringList,
}

impl ScriptedPlainReader {
    fn new(
        responses: Vec<rustyline::Result<String>>,
    ) -> (Self, SharedStringList, SharedStringList) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let history = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                responses: responses.into(),
                recorded_prompts: Arc::clone(&prompts),
                history: Arc::clone(&history),
            },
            prompts,
            history,
        )
    }
}

impl PlainLineReader for ScriptedPlainReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
        self.recorded_prompts
            .lock()
            .expect("lock prompts")
            .push(prompt.to_owned());
        self.responses
            .pop_front()
            .unwrap_or(Err(ReadlineError::Eof))
    }

    fn add_history(&mut self, line: &str) {
        self.history
            .lock()
            .expect("lock history")
            .push(line.to_owned());
    }

    fn clear_screen(&mut self) {}
}

#[test]
fn plain_slash_completion_matches_prefix_and_preserves_utf8_boundaries() {
    let (start, all) = complete_slash_candidates("/", 1);
    assert_eq!(start, 0);
    for expected in ["/help", "/stats", "/tree", "/bb", "/compact", "/clear", "/exit", "/quit"] {
        assert!(
            all.iter().any(|p| p.replacement == expected),
            "missing slash candidate {expected}"
        );
    }

    let (start_ws, stats) = complete_slash_candidates("   /st", 6);
    assert_eq!(start_ws, 3);
    assert!(stats.iter().any(|p| p.replacement == "/stats"));
    assert!(stats.iter().any(|p| p.replacement == "/status"));

    let (start_stat, stat_exact) = complete_slash_candidates("   /stat", 8);
    assert_eq!(start_stat, 3);
    assert!(stat_exact.iter().any(|p| p.replacement == "/stats"));

    let (_, tree_cmds) = complete_slash_candidates("/tree", 5);
    assert_eq!(tree_cmds.len(), 2);

    let (_, none) = complete_slash_candidates("hello world", 11);
    assert!(none.is_empty());

    // Mid-UTF-8 byte position inside CJK character must clamp safely without panicking.
    let cjk = "中文 /he";
    let (s, pairs) = complete_slash_candidates(cjk, 1);
    assert_eq!(s, 0);
    assert!(pairs.is_empty());
}

#[test]
fn plain_hitl_approval_and_ask_user_parsing_and_fail_closed() {
    for yes in ["y", "Y", "yes", "YES", "approve"] {
        let (resp, out) = parse_approval_response(Ok(yes.to_owned()), "bash_pty");
        assert!(resp.approved, "expected approval for '{yes}'");
        assert_eq!(out, HitlReadOutcome::Continue);
    }
    for no in ["n", "no", "maybe", ""] {
        let (resp, out) = parse_approval_response(Ok(no.to_owned()), "bash_pty");
        assert!(!resp.approved, "expected rejection for '{no}'");
        assert_eq!(out, HitlReadOutcome::Continue);
    }
    let (eof_resp, eof_out) = parse_approval_response(Err(ReadlineError::Eof), "bash_pty");
    assert!(!eof_resp.approved);
    assert_eq!(eof_out, HitlReadOutcome::Eof);

    let (int_resp, int_out) = parse_approval_response(Err(ReadlineError::Interrupted), "bash_pty");
    assert!(!int_resp.approved);
    assert_eq!(int_out, HitlReadOutcome::Interrupted);

    let req_with_default = AskUserRequest {
        session_id: SessionId::new(),
        agent_id: AgentId::from_string("worker"),
        question: "Proceed?".to_owned(),
        options: vec!["staging".to_owned(), "prod".to_owned()],
        default_option: Some("staging".to_owned()),
        multi_select: false,
        high_risk: false,
        };
    let (custom, _) = parse_ask_user_response(Ok("prod\n".to_owned()), &req_with_default);
    assert!(custom.answered);
    assert_eq!(custom.answer, "prod");

    let (def, _) = parse_ask_user_response(Ok("   ".to_owned()), &req_with_default);
    assert!(def.answered);
    assert_eq!(def.answer, "staging");

    // EOF must fail-closed even when default_option is Some!
    let (eof_ask, eof_ask_out) =
        parse_ask_user_response(Err(ReadlineError::Eof), &req_with_default);
    assert!(!eof_ask.answered);
    assert_eq!(eof_ask_out, HitlReadOutcome::Eof);

    let req_no_default = AskUserRequest {
        default_option: None,
        ..req_with_default
    };
    let (empty_no_def, _) = parse_ask_user_response(Ok(String::new()), &req_no_default);
    assert!(!empty_no_def.answered);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_multiturn_slash_and_quit_integration() {
    let ws = TempDirGuard::new("plain_multi");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Turn 1 reply",
                        "tool_calls": [],
                        "usage": { "input_tokens": 100, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Turn 2 reply",
                        "tool_calls": [],
                        "usage": { "input_tokens": 140, "output_tokens": 12, "cached_tokens": 90, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn controller");

    let (reader, _prompts, history) = ScriptedPlainReader::new(vec![
        Ok("hello".to_owned()),
        Ok("follow up".to_owned()),
        Ok("/stats".to_owned()),
        Ok("/tree".to_owned()),
        Ok("/quit".to_owned()),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));

    run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    let events = ctrl.event_log().all_events().await.expect("all events");
    let model_responses: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ModelResponse { .. }))
        .collect();
    assert_eq!(model_responses.len(), 2);

    let reqs: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ModelRequest {
                static_prefix_hash, ..
            } => Some(static_prefix_hash.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0], reqs[1], "KV-cache static prefix hash must remain invariant");
    assert_eq!(
        *history.lock().expect("history"),
        vec!["hello".to_owned(), "follow up".to_owned()]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_initial_prompt_and_immediate_eof_completes_turn() {
    let ws = TempDirGuard::new("plain_init_eof");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Initial prompt completed.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 50, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("hello".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn controller");

    let (reader, _, _) = ScriptedPlainReader::new(vec![Err(ReadlineError::Eof)]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));

    run_plain_with_driver(
        ctrl.clone(),
        event_rx,
        hitl_rx,
        driver,
        Some("hello".to_owned()),
        false,
    )
    .await
    .expect("run_plain");

    let events = ctrl.event_log().all_events().await.expect("events");
    let responses = events
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ModelResponse { .. }))
        .count();
    assert_eq!(responses, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_whitespace_initial_prompt_skips_turn() {
    let ws = TempDirGuard::new("plain_ws_prompt");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({ "schema_version": 1, "turns": [] }),
    );
    let profile = load_local_test_profile(&[]);
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("   ".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn controller");

    let (reader, _, _) = ScriptedPlainReader::new(vec![Ok("/quit".to_owned())]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));

    run_plain_with_driver(
        ctrl.clone(),
        event_rx,
        hitl_rx,
        driver,
        Some("   ".to_owned()),
        false,
    )
    .await
    .expect("run_plain");

    let events = ctrl.event_log().all_events().await.expect("events");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.payload, EventPayload::ModelRequest { .. }))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_double_ctrl_c_idle_exits_and_non_utf8_recovers() {
    let ws = TempDirGuard::new("plain_ctrl_c_utf8");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Recovered after non-UTF8",
                        "tool_calls": [],
                        "usage": { "input_tokens": 50, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn controller");

    let (reader, _, _) = ScriptedPlainReader::new(vec![
        Err(ReadlineError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        ))),
        Ok("hello".to_owned()),
        Err(ReadlineError::Interrupted),
        Err(ReadlineError::Interrupted),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));

    run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, true)
        .await
        .expect("run_plain");

    let events = ctrl.event_log().all_events().await.expect("events");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::ModelResponse { .. }))
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_hitl_approve_reject_and_eof_fail_closed() {
    let ws = TempDirGuard::new("plain_hitl");
    std::fs::write(ws.path().join("ok.txt"), "bye\n").expect("write ok");
    std::fs::create_dir_all(ws.path().join("deny_dir")).expect("mkdir deny_dir");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            { "call_id": "c_ok", "name": "bash_pty", "arguments": { "command": "rm -f ok.txt" } },
                            { "call_id": "c_deny", "name": "bash_pty", "arguments": { "command": "rm -rf ./deny_dir" } }
                        ],
                        "usage": { "input_tokens": 50, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Done after HITL.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 60, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("Clean up files".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn controller");

    // Approve first command ("y"), reject second command ("n"), then EOF on idle prompt.
    let (reader, prompts, _) = ScriptedPlainReader::new(vec![
        Ok("y".to_owned()),
        Ok("n".to_owned()),
        Err(ReadlineError::Eof),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));

    run_plain_with_driver(
        ctrl.clone(),
        event_rx,
        hitl_rx,
        driver,
        Some("Clean up files".to_owned()),
        false,
    )
    .await
    .expect("run_plain hitl");

    assert!(!ws.path().join("ok.txt").exists(), "approved rm must execute");
    assert!(ws.path().join("deny_dir").exists(), "rejected rm -rf must be blocked");
    assert!(
        prompts
            .lock()
            .expect("prompts")
            .iter()
            .any(|p| p.contains("Approve tool execution?")),
        "HITL approval prompt must be issued"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_ask_user_eof_fails_closed_ignoring_default() {
    let ws = TempDirGuard::new("plain_ask_eof");
    let mock = write_mock_script(
        ws.path(),
        "ask_eof.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "ask_1",
                                "name": "ask_user",
                                "arguments": {
                                    "question": "Choose target",
                                    "options": ["staging", "prod"],
                                    "default_option": "staging"
                                }
                            }
                        ],
                        "usage": { "input_tokens": 40, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Handled fail-closed ask_user.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 50, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("Ask user then finish".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn controller");

    let (reader, _, _) = ScriptedPlainReader::new(vec![Err(ReadlineError::Eof)]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));

    run_plain_with_driver(
        ctrl.clone(),
        event_rx,
        hitl_rx,
        driver,
        Some("Ask user then finish".to_owned()),
        false,
    )
    .await
    .expect("run_plain ask_user eof");

    let events = ctrl.event_log().all_events().await.expect("events");
    assert!(
        events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::ToolResult { tool_name, output, .. }
                if tool_name == "ask_user"
                    && output.is_error
                    && output.metadata.get("policy_blocked") == Some(&json!(true))
                    && output.content.contains("fail-closed: EOF waiting for ask_user response")
                    && !output.content.contains("staging")
        )),
        "EOF during ask_user must fail-closed ignoring default_option: {events:?}"
    );
}
