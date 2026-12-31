//! Tests for session self-healing, content-policy repair, and file-preserving rollback.

use std::collections::BTreeSet;
use std::time::Duration;

use qioqio_core::CoreError;
use qioqio_llm::{
    POLICY_ERROR_TAG, is_content_policy_error, is_output_ceiling_error, is_rate_limit_error,
    is_transient_error,
};
use qioqio_profiles::UserAuxConfig;
use serde_json::json;

use super::tests::{TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script};
use crate::i18n::Locale;
use crate::interactive::controller::{ControllerConfig, ControllerEvent, InteractiveSessionController};
use crate::interactive::rewind::{
    collect_files_touched_from_lineage, detect_shared_workspace_hazard, load_files_touched,
    save_files_touched,
};
use crate::interactive::session_repair::{
    HealState, POLICY_FAILURE_THRESHOLD, classify_turn_failure, self_heal_enabled,
    self_heal_interval, TurnFailureClass,
};

fn core_err(msg: &str) -> anyhow::Error {
    CoreError::Model(msg.to_owned()).into()
}

#[test]
fn selfheal_policy_classifier_tags_and_failover_gating() {
    let policy_msg = format!("{POLICY_ERROR_TAG} content rejected (400): code 1301 敏感词");
    let policy = CoreError::Model(policy_msg.clone());
    assert!(is_content_policy_error(&policy));
    // Policy rejections are payload problems: never transient, never rate-limit, and never
    // eligible for failover (mirrors the output-ceiling precedent).
    assert!(!is_transient_error(&policy));
    assert!(!is_rate_limit_error(&policy));
    assert!(!is_output_ceiling_error(&policy));

    // Plain auth/model errors stay unclassified.
    assert!(!is_content_policy_error(&CoreError::Model(
        "[permanent:401] client error: invalid api key".to_owned()
    )));
    assert!(!is_content_policy_error(&CoreError::Model(
        "[transient:429] rate limited".to_owned()
    )));

    // Turn-level classification.
    assert_eq!(
        classify_turn_failure(&core_err("[transient:429] rate limited: quota")),
        TurnFailureClass::RateLimit
    );
    assert_eq!(
        classify_turn_failure(&core_err(
            "[transient:exhausted] all healthy providers in failover pool 'main' failed: [transient:429] ..."
        )),
        TurnFailureClass::RateLimit
    );
    assert_eq!(
        classify_turn_failure(&core_err(&policy_msg)),
        TurnFailureClass::ContentPolicy
    );
    assert_eq!(
        classify_turn_failure(&core_err("[permanent:401] unauthorized")),
        TurnFailureClass::Other
    );
}

#[test]
fn selfheal_settings_defaults_and_interval_clamp() {
    let aux = UserAuxConfig::default();
    assert!(self_heal_enabled(&aux), "self-heal defaults to enabled");
    assert_eq!(self_heal_interval(&aux), Duration::from_secs(300));

    let disabled = UserAuxConfig {
        self_heal: Some(false),
        ..UserAuxConfig::default()
    };
    assert!(!self_heal_enabled(&disabled));

    let custom = UserAuxConfig {
        self_heal_interval_secs: Some(7),
        ..UserAuxConfig::default()
    };
    assert_eq!(self_heal_interval(&custom), Duration::from_secs(7));

    // Non-positive configured intervals are clamped to at least one second.
    let zero = UserAuxConfig {
        self_heal_interval_secs: Some(0),
        ..UserAuxConfig::default()
    };
    assert_eq!(self_heal_interval(&zero), Duration::from_secs(1));
}

#[test]
fn selfheal_heal_state_rearm_counts_attempts() {
    let mut heal = HealState::new("pending prompt".to_owned(), None, Duration::from_secs(5));
    assert_eq!(heal.attempts, 0);
    heal.rearm(Duration::from_secs(5));
    heal.rearm(Duration::from_secs(5));
    assert_eq!(heal.attempts, 2);
    assert_eq!(POLICY_FAILURE_THRESHOLD, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selfheal_rate_limit_failure_re_drives_pending_prompt() {
    let ws = TempDirGuard::new("selfheal_quota");
    // Exhaust the in-flight transient retry budget (`DEFAULT_TRANSIENT_MAX_RETRIES + 1` = 6
    // attempts) so turn 1 fails with `[transient:exhausted]` and arms session-level self-heal,
    // which then re-drives the prompt and consumes the final success turn.
    let quota_err = json!({
        "role": "worker",
        "action": "error",
        "error": { "kind": "transient_rate_limit", "message": "quota exhausted (test)" }
    });
    let mut turns = vec![quota_err; 6];
    turns.push(mock_text_turn("healed response"));
    let mock = write_mock_script(
        ws.path(),
        "quota.json",
        json!({
            "schema_version": 1,
            "turns": turns
        }),
    );
    let aux = UserAuxConfig {
        self_heal_interval_secs: Some(1),
        ..UserAuxConfig::default()
    };
    let (ctrl, mut ev_rx, _hitl) = spawn_with_aux(ws.path(), mock, aux).await;

    ctrl.submit_input("hello quota").await.expect("submit");
    let mut armed = false;
    let mut retried = false;
    let mut completed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, ev_rx.recv()).await {
        match ev {
            ControllerEvent::SystemNotice(msg) => {
                let low = msg.to_ascii_lowercase();
                if low.contains("self-heal") {
                    if low.contains("retry 1") {
                        retried = true;
                    } else {
                        armed = true;
                    }
                }
            }
            ControllerEvent::TranscriptAdded(entry) => {
                if matches!(entry.kind, crate::interactive::history::TranscriptKind::Assistant { .. })
                    && entry.content.contains("healed response")
                {
                    completed = true;
                    break;
                }
            }
            ControllerEvent::ShutdownComplete => break,
            _ => {}
        }
    }
    assert!(armed, "self-heal arming notice missing");
    assert!(retried, "self-heal retry notice missing");
    assert!(completed, "self-heal retry never produced the healed response");
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selfheal_policy_failures_ask_user_and_accept_rolls_back_conversation() {
    let ws = TempDirGuard::new("selfheal_policy");
    // Two policy-class failures arm the repair prompt (threshold = 2).
    let policy_error = json!({
        "role": "worker",
        "action": "error",
        "error": {
            "kind": "permanent",
            "message": format!("{POLICY_ERROR_TAG} content rejected (400): code=1301 敏感词")
        }
    });
    let mock = write_mock_script(
        ws.path(),
        "policy.json",
        json!({
            "schema_version": 1,
            "turns": [policy_error.clone(), policy_error]
        }),
    );
    let (ctrl, mut ev_rx, _hitl) = spawn_with_aux(ws.path(), mock, UserAuxConfig::default()).await;

    ctrl.submit_input("maybe sensitive text").await.expect("submit");
    let events = collect_until_idle(&mut ev_rx, 10).await;
    // First failure is below threshold: no prompt yet.
    assert!(!events.iter().any(|e| matches!(e, ControllerEvent::RepairConfirmRequested(_))));

    ctrl.submit_input("second attempt").await.expect("submit 2");
    let mut repair = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while repair.is_none() {
        let ev = tokio::time::timeout_at(deadline, ev_rx.recv())
            .await
            .expect("timed out waiting for repair prompt")
            .expect("channel closed");
        if let ControllerEvent::RepairConfirmRequested(r) = ev {
            repair = Some(r);
        }
    }
    let repair = repair.expect("repair confirm never requested");
    assert_eq!(repair.failures, POLICY_FAILURE_THRESHOLD);

    // Accept: conversation rolls back; the poisoned user input leaves the active history.
    ctrl.resolve_repair(true).expect("resolve repair");
    let mut rolled_back = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, ev_rx.recv()).await {
        match ev {
            ControllerEvent::HistoryReplaced(entries) => {
                assert!(
                    !entries
                        .iter()
                        .any(|e| e.content.contains("maybe sensitive text") || e.content.contains("second attempt")),
                    "poisoned user input still in history after repair rollback"
                );
                rolled_back = true;
                break;
            }
            ControllerEvent::ErrorNotice(msg) => eprintln!("[test] error notice: {msg}"),
            ControllerEvent::SystemNotice(msg) => eprintln!("[test] notice: {msg}"),
            _ => {}
        }
    }
    assert!(rolled_back, "history never replaced after repair accept");
    ctrl.shutdown().await.expect("shutdown");
}

#[test]
fn selfheal_files_touched_manifest_and_unified_diff_extraction() {
    let session_dir = TempDirGuard::new("selfheal_manifest");

    let write_call = qioqio_core::EventPayload::ToolCall {
        call_id: qioqio_core::ToolCallId::from_string("c1".to_owned()),
        tool_name: "write".to_owned(),
        arguments: serde_json::json!({ "path": "src/main.rs", "content": "fn main() {}" }),
    };
    let patch_call = qioqio_core::EventPayload::ToolCall {
        call_id: qioqio_core::ToolCallId::from_string("c2".to_owned()),
        tool_name: "apply_patch".to_owned(),
        arguments: serde_json::json!({
            "patch": "--- a/lib/mod.rs\n+++ b/lib/mod.rs\n@@ -1 +1 @@\n-old\n+new\n--- a/deleted.rs\n+++ /dev/null\n",
            "strip_prefix": 1
        }),
    };

    let mk_env = |payload| {
        qioqio_core::EventEnvelope::new(
            None,
            qioqio_core::AgentId::from_string("worker".to_owned()),
            qioqio_core::ExecutorKind::Native,
            payload,
        )
    };
    let lineage = vec![mk_env(write_call), mk_env(patch_call)];

    let mut files = BTreeSet::new();
    collect_files_touched_from_lineage(&lineage, &mut files);
    // Unified-diff targets (incl. stripped b/ prefix) are captured; /dev/null is not.
    assert_eq!(
        files,
        BTreeSet::from(["src/main.rs".to_owned(), "lib/mod.rs".to_owned()])
    );

    save_files_touched(session_dir.path(), &files).expect("save");
    assert_eq!(load_files_touched(session_dir.path()), files);

    // Corrupt manifest tolerates a reload failure as empty.
    std::fs::write(session_dir.path().join("files_touched.json"), "{not json").unwrap();
    assert!(load_files_touched(session_dir.path()).is_empty());
}

#[test]
fn selfheal_shared_workspace_hazard_detection() {
    let tmp = TempDirGuard::new("selfheal_hazard");
    let workdir = tmp.path();

    let sessions = workdir.join(".qioqio").join("sessions");
    std::fs::create_dir_all(sessions.join("aaa")).unwrap();
    assert!(!detect_shared_workspace_hazard(workdir), "one session is fine");
    std::fs::create_dir_all(sessions.join("bbb")).unwrap();
    assert!(detect_shared_workspace_hazard(workdir), "two sessions = hazard");
}

// ---- test scaffolding ---------------------------------------------------------

fn mock_text_turn(content: &str) -> serde_json::Value {
    json!({
        "role": "worker",
        "action": "response",
        "response": { "model": "mock-model", "content": content }
    })
}

async fn spawn_with_aux(
    workdir: &std::path::Path,
    mock: std::path::PathBuf,
    aux: UserAuxConfig,
) -> (InteractiveSessionController, tokio::sync::mpsc::UnboundedReceiver<ControllerEvent>, tokio::sync::mpsc::Receiver<crate::interactive::hitl::HitlUiRequest>) {
    let mut profile = load_local_test_profile(&[]);
    // Disable in-flight failover retries so the scripted 429 actually fails the turn and
    // exercises the session-level self-heal retry actor.
    profile.model.failover.max_retries = 0;
    profile.model.fallback_models.clear();
    let cfg = ControllerConfig {
        profile,
        workdir: workdir.to_path_buf(),
        session_dir: Some(workdir.join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(workdir.join("home")),
    };
    InteractiveSessionController::spawn_with_user_aux(cfg, aux)
        .await
        .expect("spawn controller")
}
