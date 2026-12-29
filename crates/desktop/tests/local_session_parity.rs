mod ui_harness;

use std::fs;
use std::time::Duration;

use gpui_kit::TestAppContext;
use qioqio_desktop::domain::{
    ApprovalDecision, ApprovalTier, SessionStatus, TimelineItem, WorkMode,
};
use qioqio_desktop::infra::config::DesktopConfig;
use qioqio_desktop::infra::logging::TracingRingBuffer;
use qioqio_desktop::state::DesktopStore;
use qioqio_desktop::state::live_turn::find_qioqio_harness_bin;
use serde_json::{Value, json};
use ui_harness::UiDriver;

fn response<'a>(
    content: &str,
    tools: impl IntoIterator<Item = (&'a str, &'a str, Value)>,
) -> Value {
    let calls: Vec<_> = tools
        .into_iter()
        .map(|(id, name, arguments)| json!({ "call_id": id, "name": name, "arguments": arguments }))
        .collect();
    json!({
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model", "content": content, "tool_calls": calls,
            "finish_reason": if calls.is_empty() { "stop" } else { "tool_calls" },
            "usage": { "input_tokens": 15, "output_tokens": 5 },
        },
    })
}

#[gpui_kit::test]
fn local_desktop_receives_scenario_blackboard_and_high_risk_approval(cx: &mut TestAppContext) {
    let Some(binary) = find_qioqio_harness_bin() else {
        assert!(
            std::env::var_os("QIOQIO_REQUIRE_REAL_HARNESS_E2E").is_none(),
            "build qioqio-harness and set QIOQIO_HARNESS_BIN"
        );
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("workspace");
    fs::create_dir_all(&workdir).unwrap();
    fs::write(
        tmp.path().join("adjacent.md"),
        "Read-only reference for the parity test",
    )
    .unwrap();
    fs::write(workdir.join(".env"), "PARITY_PLACEHOLDER=fixture").unwrap();
    let mock_script = tmp.path().join("turn.json");
    fs::write(&mock_script, serde_json::to_vec(&json!({
        "schema_version": 1,
        "turns": [
            response("", [("s1", "switch_scenario", json!({
                "scenario": "infinity", "reason": "local documentation review",
            }))]),
            response("", [("r1", "read", json!({ "path": tmp.path().join("adjacent.md") }))]),
            response("", [("bb1", "bb_write", json!({
                "key": "notes/parity", "kind": "finding", "value": "Read-only reference reviewed",
            }))]),
            response("", [
                ("r2", "read", json!({ "path": ".env" })),
                ("r3", "read", json!({ "path": ".env" })),
            ]),
            response("Review finished.", []),
        ]
    })).unwrap()).unwrap();

    let config_path = tmp.path().join("desktop.toml");
    DesktopConfig {
        use_in_memory_db: false,
        auto_start_daemon: false,
        ..DesktopConfig::default()
    }
    .save(&config_path)
    .unwrap();
    let ui = UiDriver::launch(cx);
    let thread_id = ui.store_update(cx, |store| {
        *store = DesktopStore::bootstrap(
            store.runtime.clone(),
            config_path,
            tmp.path().join("desktop.db"),
            false,
            TracingRingBuffer::new(),
        );
        store.disable_auto_acp_probe = true;
        store.resolved_harness_bin_override = Some(binary);
        store.live_turn_env_overrides = vec![
            (
                "QIOQIO_DESKTOP_HARNESS_MOCK_SCRIPT".to_owned(),
                mock_script.display().to_string(),
            ),
            (
                "QIOQIO_HOME".to_owned(),
                tmp.path().join("home").display().to_string(),
            ),
            ("QIOQIO_OFFLINE".to_owned(), "1".to_owned()),
            ("QIOQIO_NO_CONFIG".to_owned(), "1".to_owned()),
        ];
        store.add_project_from_path(&workdir);
        store.set_active_work_mode(WorkMode::Auto);
        store.active_thread_id.clone().unwrap()
    });

    ui.set_composer_text(cx, "Review @../adjacent.md");
    ui.click(cx, "cmp-send-circle");
    assert!(ui.wait_until(cx, Duration::from_secs(15), |store| {
        !store.pending_harness_approvals().is_empty()
    }));
    let first_id = ui.store_read(cx, |store| {
        let status = store.active_local_session_status().expect("live status");
        assert_eq!(status.scenario, "infinity");
        assert_eq!(
            status.work_mode,
            qioqio_daemon::local_session::LocalWorkMode::Auto
        );
        assert!(status.enabled_modules.len() >= 13);
        assert_eq!(status.findings_count, 1);
        assert!(status.prefix_guard_epochs.iter().all(|epoch| *epoch == 0));
        assert!(
            store
                .active_blackboard_entries()
                .iter()
                .any(|entry| entry.key == "notes/parity")
        );
        let approvals = store.pending_harness_approvals();
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].0, thread_id);
        assert_eq!(approvals[0].2, ApprovalTier::HighRisk);
        approvals[0].1.clone()
    });
    ui.assert_visible(cx, "hdr-session-scenario");
    ui.assert_absent(cx, "hdr-approvals-btn");
    ui.click(cx, format!("appr-deny-{first_id}"));
    assert!(ui.wait_until(cx, Duration::from_secs(15), |store| {
        store
            .pending_harness_approvals()
            .iter()
            .any(|item| item.1 != first_id)
    }));
    let second_id = ui.store_read(cx, |store| {
        let approvals = store.pending_harness_approvals();
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].2, ApprovalTier::HighRisk);
        assert_eq!(
            store.active_thread().unwrap().status,
            SessionStatus::PendingApproval
        );
        approvals[0].1.clone()
    });
    ui.click(cx, format!("appr-deny-{second_id}"));
    let approval_ids = [first_id, second_id];
    assert!(ui.wait_until(cx, Duration::from_secs(15), |store| {
        !store.is_local_session_busy(&thread_id) && approval_ids.iter().all(|approval_id| {
            store.active_timeline().iter().any(|item| {
                matches!(item, TimelineItem::ApprovalCard { id, resolution: Some(ApprovalDecision::Deny), .. } if id == approval_id)
            })
        })
    }));
    ui.store_read(cx, |store| {
        assert!(store.active_timeline().iter().any(|item| {
            matches!(item, TimelineItem::AssistantTurn { markdown, is_streaming: false, .. } if markdown.contains("Review finished."))
        }));
        assert!(store.pending_harness_approvals().is_empty());
    });

    ui.set_composer_text(cx, "/scenario cyber");
    ui.focus_composer(cx);
    ui.press(cx, "enter");
    assert!(ui.wait_until(cx, Duration::from_secs(15), |store| {
        !store.is_local_session_busy(&thread_id)
            && store
                .active_local_session_status()
                .is_some_and(|status| status.scenario == "cyber" && status.scenario_locked_by_user)
    }));
}
