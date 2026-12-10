use super::*;
use crate::state::live_turn::parse_stream_json_line;

fn store(dir: &tempfile::TempDir) -> DesktopStore {
    DesktopStore::bootstrap(
        Arc::new(tokio::runtime::Runtime::new().unwrap()),
        dir.path().join("desktop.toml"),
        dir.path().join("desktop.db"),
        true,
        TracingRingBuffer::new(),
    )
}

#[test]
fn delegation_progress_updates_independent_entries_and_keeps_spill_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(&dir);
    let (thread_id, turn_id, _) = store.submit_composer_text("Read local documents").unwrap();
    for frame in [
        r#"{"type":"tool_call","call_id":"one","name":"spawn_subagent","arguments":{"task":"Read the first document"}}"#,
        r#"{"type":"tool_call","call_id":"two","name":"spawn_subagent","arguments":{"task":"Read the second document"}}"#,
        r#"{"type":"subagent_progress","call_id":"two","step":2}"#,
        r#"{"type":"subagent_settled","call_id":"one","failed":false}"#,
    ] {
        store.apply_live_turn_event(parse_stream_json_line(frame, &thread_id, &turn_id).unwrap());
    }
    fn entries<'a>(store: &'a DesktopStore, turn_id: &str) -> &'a [WorkLogEntry] {
        store
            .active_timeline()
            .iter()
            .find_map(|item| match item {
                TimelineItem::AssistantTurn { id, work_log, .. } if id == turn_id => {
                    Some(work_log.as_slice())
                }
                _ => None,
            })
            .unwrap()
    }
    assert_eq!(entries(&store, &turn_id)[0].status, ToolStatus::Success);
    assert_eq!(entries(&store, &turn_id)[1].status, ToolStatus::Running);
    assert!(entries(&store, &turn_id)[1].summary.ends_with("2"));

    let result = r#"{"type":"tool_result","call_id":"one","name":"spawn_subagent","duration_ms":5,"output":"Complete fixture output","spill_path":".spills/one.txt"}"#;
    store.apply_live_turn_event(parse_stream_json_line(result, &thread_id, &turn_id).unwrap());
    let first = &entries(&store, &turn_id)[0];
    assert!(first.detail_output.contains("Complete fixture output"));
    assert!(first.detail_output.contains(".spills/one.txt"));
    assert!(!first.expanded);
}

#[test]
fn repeated_default_confirmation_never_allows_high_risk() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(&dir);
    store.apply_preset(PresetId::PendingHighRiskApproval);
    store.approvals_drawer_open = true;
    assert!(store.resolve_active_approval_key("enter"));
    assert!(store.resolve_active_approval_key("enter"));
    assert!(store.active_timeline().iter().any(|item| matches!(
        item,
        TimelineItem::ApprovalCard {
            tier: ApprovalTier::HighRisk,
            resolution: Some(ApprovalDecision::Deny),
            ..
        }
    )));
}
