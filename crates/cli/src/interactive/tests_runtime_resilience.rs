use std::time::Duration;

use iocraft::prelude::{KeyCode, KeyEvent, KeyEventKind};
use qioqio_core::{AgentId, EventEnvelope, EventPayload, ExecutorKind, ToolCallId, ToolOutput};
use qioqio_plugins::m14_frontier_ledger::{FrontierMatrix, load_frontier_summary};
use serde_json::{Value, json};

use super::controller::{ControllerConfig, ControllerEvent, InteractiveSessionController};
use super::mode_switch::InteractionMode;
use super::slash::{SlashCommand, SlashOutcome};
use super::tests::{TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script};
use crate::i18n::Locale;
use crate::ui_core::{
    ApprovalDecision, ApprovalTier, OutputDrawerState, TurnPhase, UiAction, UiController, UiEvent,
};
use crate::ui_iocraft::approval_view::AskUserCardState;

fn config(root: &TempDirGuard) -> ControllerConfig {
    let workdir = root.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let response = json!({
        "role": "worker", "action": "response", "response": {
            "model": "mock-model", "content": "Local source reviewed.", "tool_calls": [],
            "usage": { "input_tokens": 40, "output_tokens": 5 }, "finish_reason": "stop"
        }
    });
    let mut profile = load_local_test_profile(&[]);
    profile.model.static_system_prefix = Some("Stable local review prefix.\n".to_owned());
    let mock = write_mock_script(
        root.path(),
        "offline.json",
        json!({
            "schema_version": 1, "turns": [response.clone(), response]
        }),
    );
    ControllerConfig {
        profile,
        workdir,
        session_dir: Some(root.path().join("session")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(root.path().join("home")),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_and_reopen_preserve_runtime_policy_and_prefix() {
    let root = TempDirGuard::new("compact-state");
    let mut cfg = config(&root);
    cfg.profile.scenario.id = "cyber".to_owned();
    cfg.profile.model.context_window = Some(16_000);
    let skill_root = root.path().join("local-skills");
    let skill_dir = skill_root.join("review-guide");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        concat!(
            "---\nname: review-guide\ndescription: Review local documentation\n",
            "iron_rules: [Preserve source documentation]\n---\nReview local notes carefully.\n",
        ),
    )
    .unwrap();
    let skills = &mut cfg.profile.plugins.config.m02_progressive_skills;
    skills.skills_dirs.push(skill_root.display().to_string());
    skills.force_enable.push("review-guide".to_owned());
    let secret = root.path().join("secret.conf");
    std::fs::write(&secret, "local fixture").unwrap();
    let (controller, mut events, _) = InteractiveSessionController::spawn(cfg.clone())
        .await
        .unwrap();
    controller
        .execute_slash(SlashCommand::Scenario(Some("cyber".to_owned())))
        .await
        .unwrap();
    controller
        .execute_slash(SlashCommand::Mode(Some("plan".to_owned())))
        .await
        .unwrap();
    let author = AgentId::from("worker");
    FrontierMatrix::register_surface(
        controller.blackboard().as_ref(),
        "local-document",
        &["review"],
        1.0,
        false,
        &author,
    )
    .await
    .unwrap();
    let rule = "[PINNED][skill:review-guide] Preserve source documentation";
    controller
        .submit_input(format!(
            "Review @../secret.conf\n{}",
            "source notes ".repeat(200)
        ))
        .await
        .unwrap();
    collect_until_idle(&mut events, 10).await;
    let before = load_frontier_summary(controller.blackboard().as_ref())
        .await
        .unwrap();
    assert_eq!(before.total, 1);
    let outcome = controller
        .compact_structured(Some(600), Some(1), None)
        .await
        .unwrap();
    assert!(outcome.compacted);
    assert!(outcome.summary.unwrap().contains(rule));
    assert_eq!(controller.interaction_mode(), InteractionMode::PlanMode);
    assert!(qioqio_tools::explicit_read_grants::is_session_read_granted(
        controller.session_id(),
        &secret
    ));
    assert_eq!(
        load_frontier_summary(controller.blackboard().as_ref())
            .await
            .unwrap(),
        before
    );
    assert!(
        controller
            .prefix_guard_epochs()
            .iter()
            .all(|&epoch| epoch == 0)
    );
    controller.shutdown().await.unwrap();

    cfg.resume = cfg.session_dir.clone();
    let (reopened, mut events, _) = InteractiveSessionController::spawn(cfg).await.unwrap();
    assert_eq!(reopened.interaction_mode(), InteractionMode::PlanMode);
    assert!(
        reopened
            .session()
            .pinned_constraints()
            .await
            .iter()
            .any(|line| line == rule)
    );
    assert!(qioqio_tools::explicit_read_grants::is_session_read_granted(
        reopened.session_id(),
        &secret
    ));
    assert_eq!(
        load_frontier_summary(reopened.blackboard().as_ref())
            .await
            .unwrap(),
        before
    );
    assert!(matches!(
        reopened.execute_slash(SlashCommand::Scenario(None)).await.unwrap(),
        SlashOutcome::Output(status) if status.contains("cyber (locked)")
    ));
    let context = reopened.collect_telemetry().await.context;
    assert_eq!(context.autocompact_trigger_tokens, 8_000);
    while events.try_recv().is_ok() {}
    reopened
        .submit_input(format!(
            "Review these local notes.\n{}",
            "reference material ".repeat(3500)
        ))
        .await
        .unwrap();
    let collected = collect_until_idle(&mut events, 10).await;
    let trace = std::fs::read_to_string(reopened.session_dir().join("llm_trace.jsonl")).unwrap();
    let requests: Vec<Value> = trace
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        requests.len() >= 2,
        "expected >=2 traced LLM requests, got {}; collected={collected:?}",
        requests.len()
    );
    let first_request = &requests[0]["request"];
    assert!(
        first_request["static_system_prefix"]
            .as_str()
            .unwrap()
            .starts_with("Stable local review prefix.\n")
    );
    assert!(requests.iter().all(|record| {
        record["request"]["static_system_prefix"] == first_request["static_system_prefix"]
            && record["request"]["prefix_hash"] == first_request["prefix_hash"]
    }));
    assert!(requests.iter().all(|record| {
        let msgs = record["request"]["messages"].to_string();
        msgs.contains("<forced_skill name=\\\"review-guide\\\"")
            || msgs.contains("<forced_skill_index name=\\\"review-guide\\\"")
    }));
    assert!(
        reopened
            .event_log()
            .all_events()
            .await
            .unwrap()
            .iter()
            .filter(|event| { matches!(event.payload, EventPayload::CompactionCheckpoint { .. }) })
            .count()
            >= 2
    );
    assert!(
        reopened
            .prefix_guard_epochs()
            .iter()
            .all(|&epoch| epoch == 0)
    );
    reopened.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delegation_events_refresh_before_the_batch_returns_and_keep_drawer_output() {
    let root = TempDirGuard::new("progress");
    let (controller, _events, hitl) = InteractiveSessionController::spawn(config(&root))
        .await
        .unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut ui = UiController::spawn(controller.clone(), rx, hitl)
        .await
        .unwrap();
    let emit = |payload| {
        tx.send(ControllerEvent::EventObserved(EventEnvelope::new(
            None,
            AgentId::from("worker"),
            ExecutorKind::Native,
            payload,
        )))
        .unwrap()
    };
    for id in ["one", "two", "three"] {
        emit(EventPayload::ToolCall {
            call_id: ToolCallId::from(id),
            tool_name: "spawn_subagent".to_owned(),
            arguments: json!({"task": format!("Read document {id}")}),
        });
    }
    let progress = |id: &str, stream: &str, content: &str| EventPayload::ExternalAgentOutput {
        executor_id: id.to_owned(),
        stream: stream.to_owned(),
        content: content.to_owned(),
        is_final: false,
    };
    emit(progress("two", "subagent_progress", "2"));
    emit(progress("one", "subagent_settled", "completed"));
    tokio::time::timeout(
        Duration::from_secs(3),
        ui.snapshot_rx.wait_for(|state| {
            state.subagent_activity.len() == 3
                && state
                    .subagent_activity
                    .iter()
                    .filter(|agent| !agent.running)
                    .count()
                    == 1
                && state.subagent_activity[1].step == Some(2)
        }),
    )
    .await
    .unwrap()
    .unwrap();

    let detail = "Full local detail\n[raw spill: .spills/one.txt]";
    emit(EventPayload::ToolResult {
        call_id: ToolCallId::from("one"),
        tool_name: "spawn_subagent".to_owned(),
        output: ToolOutput::ok(detail),
        duration_ms: 4,
    });
    let entry = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let UiEvent::OutputExpandable(entry) = ui.event_rx.recv().await.unwrap() {
                break entry;
            }
        }
    })
    .await
    .unwrap();
    let mut drawer = OutputDrawerState::new();
    drawer.push(entry);
    assert!(drawer.toggle());
    assert_eq!(drawer.active_entry().unwrap().full_content, detail);
    controller.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_read_grant_still_requires_deny_default_for_sensitive_writes() {
    let root = TempDirGuard::new("high-risk");
    let mut cfg = config(&root);
    // Opt into interactive HITL escalation for high-risk sensitive writes instead of immediate
    // fail-closed blocking so we verify the Deny-default AskUser card behavior.
    cfg.profile.plugins.config.m10_safety_guard.fail_closed = false;
    let path = cfg.workdir.join(".env");
    std::fs::write(&path, "FIXTURE=original\n").unwrap();
    let turns = [
        ("read", json!({"path": ".env"})),
        ("write", json!({"path": ".env", "content": "changed"})),
        ("edit", json!({"path": ".env", "edits": [{"old_text": "FIXTURE=original", "new_text": "FIXTURE=changed"}]})),
    ].into_iter().enumerate().map(|(index, (name, arguments))| json!({
        "role": "worker", "action": "response", "response": {
            "model": "mock-model", "content": "", "finish_reason": "tool_calls",
            "tool_calls": [{"call_id": format!("call-{index}"), "name": name, "arguments": arguments}],
        }
    })).chain([json!({
        "role": "worker", "action": "response", "response": {
            "model": "mock-model", "content": "Kept the configuration intact.", "finish_reason": "stop",
            "tool_calls": [],
        }
    })]).collect::<Vec<_>>();
    cfg.mock_script = Some(write_mock_script(
        root.path(),
        "guard.json",
        json!({
            "schema_version": 1, "turns": turns
        }),
    ));
    let (controller, events, hitl) = InteractiveSessionController::spawn(cfg).await.unwrap();
    controller
        .execute_slash(SlashCommand::Mode(Some("auto".to_owned())))
        .await
        .unwrap();
    let mut ui = UiController::spawn(controller.clone(), events, hitl)
        .await
        .unwrap();
    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "Inspect @.env".to_owned(),
        })
        .unwrap();

    let mut prompted = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match ui.event_rx.recv().await.unwrap() {
                UiEvent::ApprovalRequested(prompt) => {
                    assert_eq!(prompt.tier, ApprovalTier::HighRisk);
                    prompted.push(format!("'{}': {}", prompt.tool_name, prompt.reason));
                    ui.action_tx
                        .send(UiAction::ResolveApproval {
                            id: prompt.id,
                            decision: ApprovalDecision::Deny,
                        })
                        .unwrap();
                }
                UiEvent::AskUser(prompt) => {
                    assert!(prompt.high_risk);
                    prompted.push(prompt.question.clone());
                    let id = prompt.id;
                    let mut card = AskUserCardState::new(prompt);
                    let key = KeyEvent::new(KeyEventKind::Press, KeyCode::Enter);
                    let answer = card.handle_key(&key).flatten().unwrap();
                    assert_eq!(answer, "3) Deny");
                    ui.action_tx
                        .send(UiAction::ResolveAskUser { id, answer })
                        .unwrap();
                }
                UiEvent::TurnPhase(TurnPhase::Idle) => break,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(prompted.len(), 2);
    assert!(prompted[0].contains("'write'"));
    assert!(prompted[1].contains("'edit'"));
    let events = controller.event_log().all_events().await.unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.payload, EventPayload::ToolResult { tool_name, output, .. }
            if tool_name == "read" && !output.is_error
    )));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "FIXTURE=original\n");
    controller.shutdown().await.unwrap();
}
