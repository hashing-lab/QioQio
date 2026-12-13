//! Only used by the Unix GPUI interaction test and the offscreen capture.
use gpui_kit::ElementId;
use qioqio_desktop::domain::{TimelineItem, WorkMode};
use qioqio_desktop::state::DesktopStore;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

pub fn configure(store: &mut DesktopStore, root: &Path) {
    let host = root.join("offline-host");
    std::fs::write(&host, include_str!("delegations.py")).unwrap();
    std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o700)).unwrap();
    store.resolved_harness_bin_override = Some(host);
    store.config.use_in_memory_db = false;
    store.config.auto_checkpoint = false;
    store.config.default_work_mode = WorkMode::Act;
    store.live_turn_env_overrides = vec![("QIOQIO_OFFLINE".into(), "1".into())];
    store.onboarding_open = false;
    store.toasts.clear();
}

pub fn entry(store: &DesktopStore, call: &str) -> Option<ElementId> {
    store.active_timeline().iter().find_map(|item| match item {
        TimelineItem::AssistantTurn { id, work_log, .. }
            if work_log.iter().any(|e| e.id == call) =>
        {
            Some(ElementId::Name(format!("child-open-{id}-{call}").into()))
        }
        _ => None,
    })
}

/// Offline model responses only. The host, delegation, queue and receipt are all native.
pub fn native(s: &mut DesktopStore, root: &Path, binary: std::ffi::OsString) {
    let script = root.join("documentation.json");
    std::fs::write(root.join("README.md"), "Documentation draft").unwrap();
    let response = |text: &str, calls: Vec<serde_json::Value>| {
        serde_json::json!({
            "role":"worker", "action":"response", "response": {
                "model":"offline-docs", "content":text, "tool_calls":calls,
                "finish_reason":if calls.is_empty() {"stop"} else {"tool_calls"},
                "usage":{"input_tokens":12,"output_tokens":8},
            }
        })
    };
    let call = |id: &str, name: &str, args: serde_json::Value| {
        response(
            "",
            vec![serde_json::json!({"call_id":id,"name":name,"arguments":args})],
        )
    };
    for page in ["index.md", "guide.md", "terms.md"] {
        std::fs::write(root.join(page), "Documentation draft").unwrap();
    }
    let turns = vec![
        call(
            "mode",
            "switch_scenario",
            serde_json::json!({"scenario":"infinity","reason":"Review the documentation"}),
        ),
        call(
            "review",
            "spawn_subagent",
            serde_json::json!({"executor":"native","strategy":"static_search","task":"核对入门指南目录和文档索引"}),
        ),
        call("read1", "read", serde_json::json!({"path":"README.md"})),
        call("read2", "read", serde_json::json!({"path":"index.md"})),
        call("read3", "read", serde_json::json!({"path":"guide.md"})),
        call("read4", "read", serde_json::json!({"path":"terms.md"})),
        response("已核对入门指南的目录与索引。", vec![]),
        response("Review complete.", vec![]),
    ];
    std::fs::write(
        &script,
        serde_json::to_vec(&serde_json::json!({"schema_version":1,"turns":turns})).unwrap(),
    )
    .unwrap();
    s.resolved_harness_bin_override = Some(binary.into());
    assert!(s.resolved_harness_bin_override.as_ref().unwrap().is_file());
    s.config.use_in_memory_db = false;
    s.config.default_work_mode = qioqio_desktop::domain::WorkMode::Act;
    s.config.auto_checkpoint = false;
    s.sidebar_open = false;
    s.live_turn_env_overrides = vec![
        ("QIOQIO_OFFLINE".into(), "1".into()),
        ("QIOQIO_NO_CONFIG".into(), "1".into()),
        (
            "QIOQIO_HOME".into(),
            root.join("home").display().to_string(),
        ),
        (
            "QIOQIO_DESKTOP_HARNESS_MOCK_SCRIPT".into(),
            script.display().to_string(),
        ),
        ("QIOQIO_MOCK_RESPONSE_DELAY_MS".into(), "1800".into()),
    ];
    s.onboarding_open = false;
    s.toasts.clear();
}

pub fn ready(s: &DesktopStore) -> bool {
    s.active_timeline().iter().any(|item| {
        let TimelineItem::AssistantTurn { work_log, .. } = item else {
            return false;
        };
        work_log
            .iter()
            .any(|e| e.id == "review" && !e.summary.is_empty())
    })
}
