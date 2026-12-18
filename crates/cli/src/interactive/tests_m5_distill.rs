use std::collections::VecDeque;

use qioqio_core::{
    AgentId, EventEnvelope, EventPayload, ExecutorKind, FinishReason, HookStage, ToolCallId,
    ToolOutput,
};
use qioqio_plugins::m02_progressive_skills::parse_skill_md;
use qioqio_profiles::ProfileConfig;
use rustyline::error::ReadlineError;
use serde_json::json;

use super::tests::{TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script};
use crate::i18n::Locale;
use crate::interactive::controller::{ControllerConfig, ControllerEvent, InteractiveSessionController};
use crate::interactive::distill::{
    build_distilled_skill_md, default_skill_name, extract_latest_verified_recovery,
    validate_skill_name,
};
use crate::interactive::plain::{PlainInputDriver, PlainLineReader, run_plain_with_driver};
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command};
use crate::policy::SecretRedactor;

struct ScriptedPlainReader {
    responses: VecDeque<rustyline::Result<String>>,
}

impl ScriptedPlainReader {
    fn new(responses: Vec<rustyline::Result<String>>) -> Self {
        Self {
            responses: responses.into(),
        }
    }
}

impl PlainLineReader for ScriptedPlainReader {
    fn read_line(&mut self, _prompt: &str) -> rustyline::Result<String> {
        self.responses.pop_front().unwrap_or(Err(ReadlineError::Eof))
    }

    fn add_history(&mut self, _line: &str) {}
    fn clear_screen(&mut self) {}
}

#[test]
fn distill_unit_recovery_validation_and_secret_redaction() {
    assert_eq!(validate_skill_name("fix_build-1").unwrap(), "fix_build-1");
    for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "-flag", ".hidden"] {
        assert!(validate_skill_name(bad).is_err(), "expected {bad:?} rejected");
    }

    let normal_events = vec![
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "say hi".to_owned(),
                metadata: Default::default(),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "hi".to_owned(),
                tool_calls: vec![],
                usage: Default::default(),
                finish_reason: FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            },
        ),
    ];
    assert!(extract_latest_verified_recovery(&normal_events, Some(true)).is_none());

    let recovery_events = vec![
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "fix cargo check failure".to_owned(),
                metadata: Default::default(),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: ToolCallId::from_string("c1"),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({"command": "TOKEN=sk-distill-secret-887766 ./run.sh"}),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("c1"),
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::err("error with sk-distill-secret-887766"),
                duration_ms: 10,
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("c2"),
                tool_name: "write".to_owned(),
                output: ToolOutput::ok("fixed file"),
                duration_ms: 5,
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "recovered and verified".to_owned(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            },
        ),
    ];
    let trace = extract_latest_verified_recovery(&recovery_events, Some(true))
        .expect("expected recovery trace");
    let auto_name = default_skill_name(&trace);
    assert!(validate_skill_name(&auto_name).is_ok());

    let mut cfg = ProfileConfig::default();
    cfg.plugins.enabled.push("m10_safety_guard".to_owned());
    let redactor = SecretRedactor::from_profile(&cfg, vec!["sk-distill-secret-887766".to_owned()]);
    let md = build_distilled_skill_md(&auto_name, &trace, &redactor).expect("build SKILL.md");
    assert!(!md.contains("sk-distill-secret-887766"), "secret leaked:\n{md}");
    assert!(md.contains("[REDACTED]"));
    for h in ["## When to Use", "## Procedure", "## Pitfalls", "## Verification"] {
        assert!(md.contains(h), "missing {h} in:\n{md}");
    }
    let (fm, _) = parse_skill_md(&md).expect("M02 parse_skill_md");
    assert_eq!(fm.name, auto_name);

    let m07_events = vec![
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "repair test".to_owned(),
                metadata: Default::default(),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::HookDecision {
                stage: HookStage::OnStop,
                plugin_id: "m07_deterministic_verifier".to_owned(),
                decision: "retry".to_owned(),
                reason: Some("cargo test failed".to_owned()),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::VerificationResult {
                verifier: "m07_deterministic_verifier".to_owned(),
                passed: true,
                summary: "all checks passed".to_owned(),
                diagnostics: vec![],
            },
        ),
    ];
    assert!(extract_latest_verified_recovery(&m07_events, Some(true)).is_some());
    assert!(extract_latest_verified_recovery(&m07_events, Some(false)).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_distill_toast_write_refresh_index_and_same_session_load() {
    let dir = TempDirGuard::new("ctrl_distill");
    let home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("sess");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    let script_path = write_mock_script(
        dir.path(),
        "mock_distill.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "normal greeting", "finish_reason": "stop" }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "reading missing file",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "d1",
                            "name": "read",
                            "arguments": { "path": "missing_input.txt" }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "writing fallback",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "d2",
                            "name": "write",
                            "arguments": { "path": "recovered.txt", "content": "ok\n" }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "recovered and verified", "finish_reason": "stop" }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "loading distilled skill",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "d3",
                            "name": "skill_load",
                            "arguments": { "name": "fix-missing-file", "section": "body" }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "skill loaded successfully", "finish_reason": "stop" }
                }
            ]
        }),
    );

    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    // v0.7.0: the default `apply_only_between_sessions = true` freezes the M02 index until the
    // next session boundary; this legacy test exercises the immediate-refresh path instead.
    profile.evolution.apply_only_between_sessions = false;

    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: workdir.clone(),
        session_dir: Some(session_dir),
        resume: None,
        initial_prompt: None,
        mock_script: Some(script_path),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(home),
    })
    .await
    .expect("spawn controller");

    ctrl.submit_input("hello").await.unwrap();
    let evs1 = collect_until_idle(&mut ev_rx, 15).await;
    assert!(!evs1.iter().any(|e| matches!(e, ControllerEvent::SystemNotice(s) if s.contains("/distill"))));
    assert!(
        execute_slash_command(
            parse_slash_command("/distill no-recovery").unwrap().unwrap(),
            &ctrl,
        )
        .await
        .is_err()
    );

    ctrl.submit_input("recover file").await.unwrap();
    let evs2 = collect_until_idle(&mut ev_rx, 15).await;
    assert!(
        evs2.iter()
            .any(|e| matches!(e, ControllerEvent::SystemNotice(s) if s.contains("/distill"))),
        "expected /distill recovery toast in {evs2:?}"
    );

    assert!(
        execute_slash_command(SlashCommand::Distill(Some("../escape".to_owned())), &ctrl)
            .await
            .is_err()
    );

    let out = execute_slash_command(
        SlashCommand::Distill(Some("fix-missing-file".to_owned())),
        &ctrl,
    )
    .await
    .expect("distill preview");
    let SlashOutcome::ConfirmDistill(pending) = out else {
        panic!("expected ConfirmDistill, got {out:?}");
    };
    let written = execute_slash_command(SlashCommand::ConfirmDistill(pending), &ctrl)
        .await
        .expect("confirm distill");
    assert!(matches!(written, SlashOutcome::Output(s) if s.contains("SKILL.md")));

    let skill_path = workdir.join(".agents/skills/fix-missing-file/SKILL.md");
    assert!(skill_path.is_file());

    ctrl.submit_input("load skill").await.unwrap();
    let evs3 = collect_until_idle(&mut ev_rx, 15).await;
    assert!(
        evs3.iter().any(|e| matches!(
            e,
            ControllerEvent::EventObserved(env)
                if matches!(&env.payload, EventPayload::ToolResult { tool_name, output, .. }
                    if tool_name == "skill_load" && !output.is_error && output.content.contains("## When to Use"))
        )),
        "expected same-session skill_load to succeed after M02::refresh_index"
    );

    ctrl.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_distill_cancel_no_clobber_and_auto_name_confirm() {
    let dir = TempDirGuard::new("plain_distill_noclobber");
    let home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("sess");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(workdir.join(".agents/skills/dup-skill")).unwrap();
    let dup_path = workdir.join(".agents/skills/dup-skill/SKILL.md");
    std::fs::write(&dup_path, "ORIGINAL_BODY\n").unwrap();

    let script_path = write_mock_script(
        dir.path(),
        "mock_plain_distill.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "reading missing",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "p1",
                            "name": "read",
                            "arguments": { "path": "nope.txt" }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "writing fix",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "p2",
                            "name": "write",
                            "arguments": { "path": "fixed.txt", "content": "done\n" }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "recovered", "finish_reason": "stop" }
                }
            ]
        }),
    );

    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();

    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: workdir.clone(),
        session_dir: Some(session_dir),
        resume: None,
        initial_prompt: None,
        mock_script: Some(script_path),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(home),
    })
    .await
    .expect("spawn controller");

    // First cancel dup-skill (preserving ORIGINAL_BODY), then run /distill with omitted name + 'y'
    let driver = PlainInputDriver::from_reader(Box::new(ScriptedPlainReader::new(vec![
        Ok("recover".to_owned()),
        Ok("/distill dup-skill".to_owned()),
        Ok("n".to_owned()),
        Ok("/distill".to_owned()),
        Ok("y".to_owned()),
        Ok("/quit".to_owned()),
    ])));
    run_plain_with_driver(ctrl, ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    assert_eq!(std::fs::read_to_string(&dup_path).unwrap(), "ORIGINAL_BODY\n");
    let entries: Vec<_> = std::fs::read_dir(workdir.join(".agents/skills"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy() != "dup-skill")
        .collect();
    assert_eq!(entries.len(), 1, "expected auto-generated skill dir");
    let auto_skill_md = entries[0].path().join("SKILL.md");
    assert!(auto_skill_md.is_file());
    let content = std::fs::read_to_string(&auto_skill_md).unwrap();
    for h in ["## When to Use", "## Procedure", "## Pitfalls", "## Verification"] {
        assert!(content.contains(h), "missing {h} in:\n{content}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn distill_rejects_unrecovered_tool_error_with_only_stop_model_response() {
    // 1. Unit check: ToolResult(err) followed only by stop ModelResponse with live_verified=Some(true) is NOT a verified recovery
    let unrecovered_events = vec![
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "fetch blocked url".to_owned(),
                metadata: Default::default(),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: ToolCallId::from_string("u1"),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({"command": "curl http://blocked.local"}),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("u1"),
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::err("403 Forbidden"),
                duration_ms: 10,
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "t1 done".to_owned(),
                tool_calls: vec![],
                usage: Default::default(),
                finish_reason: FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            },
        ),
    ];
    assert!(
        extract_latest_verified_recovery(&unrecovered_events, Some(true)).is_none(),
        "unrecovered tool error followed only by ModelResponse must not trigger recovery"
    );

    // 2. Controller check with stop_verify_commands = []: zero toast and /distill rejects
    let dir = TempDirGuard::new("distill_no_false_toast");
    let home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("sess");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    let script_path = write_mock_script(
        dir.path(),
        "mock_unrecovered.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "reading missing file",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "uf1",
                            "name": "read",
                            "arguments": { "path": "does_not_exist.txt" }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "t1 done", "finish_reason": "stop" }
                }
            ]
        }),
    );

    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();

    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir,
        session_dir: Some(session_dir),
        resume: None,
        initial_prompt: None,
        mock_script: Some(script_path),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(home),
    })
    .await
    .expect("spawn controller");

    ctrl.submit_input("try missing read").await.unwrap();
    let evs = collect_until_idle(&mut ev_rx, 15).await;
    assert!(
        !evs.iter().any(|e| matches!(e, ControllerEvent::SystemNotice(s) if s.contains("/distill"))),
        "must not emit false-positive /distill toast on unrecovered tool failure: {evs:?}"
    );
    assert!(
        execute_slash_command(SlashCommand::Distill(Some("should-fail".to_owned())), &ctrl)
            .await
            .is_err(),
        "/distill must reject when no post-failure tool success or verification passed"
    );

    ctrl.shutdown().await.unwrap();
}
