use super::*;

#[test]
fn loads_and_rolls_back_real_jsonl_tree_event_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Runtime::new().expect("rt");
    let log_path = dir.path().join("events.jsonl");
    let log = qioqio_core::JsonlTreeEventLog::open(&log_path).expect("open");
    let e1 = qioqio_core::EventEnvelope::new(
        None,
        qioqio_core::AgentId::new(),
        qioqio_core::ExecutorKind::Native,
        qioqio_core::EventPayload::UserInput {
            content: "First question".to_owned(),
            metadata: std::collections::BTreeMap::new(),
        },
    );
    let e1_id = e1.id.clone();
    let e2 = qioqio_core::EventEnvelope::new(
        Some(e1_id.clone()),
        qioqio_core::AgentId::new(),
        qioqio_core::ExecutorKind::Native,
        qioqio_core::EventPayload::ModelResponse {
            content: "First answer".to_owned(),
            tool_calls: Vec::new(),
            usage: qioqio_core::TokenUsage::default(),
            model: "test".to_owned(),
            finish_reason: qioqio_core::FinishReason::Stop,
        },
    );
    rt.block_on(async {
        qioqio_core::EventLog::append(&log, e1).await.unwrap();
        qioqio_core::EventLog::append(&log, e2).await.unwrap();
    });

    let events = load_thread_session_events(dir.path());
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, "user");
    assert!(!events[0].is_head);
    assert_eq!(events[1].kind, "assistant");
    assert!(events[1].is_head);

    rollback_thread_session_to(&rt, dir.path(), e1_id.as_str()).expect("rollback");
    let after = load_thread_session_events(dir.path());
    assert!(after[0].is_head);
    assert!(!after[1].is_head);
    let reopened = qioqio_core::JsonlTreeEventLog::open(&log_path).expect("reopen");
    let head = rt
        .block_on(async { qioqio_core::EventLog::head(&reopened).await })
        .expect("head");
    assert_eq!(head, Some(e1_id));
}

#[test]
fn parses_stream_json_reasoning_text_tool_and_final_result() {
    let r = parse_stream_json_line(
        r#"{"type":"reasoning_delta","request_id":"r1","attempt":0,"delta":"step 1"}"#,
        "t1",
        "turn1",
    )
    .expect("reasoning");
    assert!(matches!(r, LiveTurnEvent::ThinkingDelta { delta, .. } if delta == "step 1"));

    let t = parse_stream_json_line(
        r#"{"type":"text_delta","request_id":"r1","attempt":0,"delta":"hello"}"#,
        "t1",
        "turn1",
    )
    .expect("text");
    assert!(matches!(t, LiveTurnEvent::MarkdownChunk { chunk, .. } if chunk == "hello"));

    let tool = parse_stream_json_line(
        r#"{"type":"tool_call_delta","call_id":"c1","name":"read"}"#,
        "t1",
        "turn1",
    )
    .expect("tool");
    assert!(
        matches!(tool, LiveTurnEvent::ToolUpdate { entry, .. } if entry.title == "read" && entry.kind == ToolKind::Read)
    );

    let done = parse_stream_json_line(
        r#"{"type":"final_result","result":{"final_response":"ALL DONE","total_input_tokens":50,"total_output_tokens":12}}"#,
        "t1",
        "turn1",
    )
    .expect("final");
    assert!(matches!(
        done,
        LiveTurnEvent::TurnComplete {
            final_text: Some(txt),
            tokens_in: 50,
            tokens_out: 12,
            ..
        } if txt == "ALL DONE"
    ));
}

#[test]
fn loads_blackboard_jsonl_entries_with_latest_key_winning() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bb_path = dir.path().join("blackboard.jsonl");
    std::fs::write(
        &bb_path,
        concat!(
            r#"{"key":"plan/step1","owner":"agent-a","status":"claimed","value":"draft"}"#,
            "\n",
            r#"{"key":"plan/step1","owner":"agent-a","status":"done","value":"verified"}"#,
            "\n",
            r#"{"key":"finding/bug1","author":"auditor","layer":"semantic","content":"reentrancy guard missing"}"#,
            "\n"
        ),
    )
    .expect("write blackboard");

    let entries = load_workspace_blackboard_entries(None, Some(dir.path()));
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].key, "finding/bug1");
    assert_eq!(entries[0].owner, "auditor");
    assert_eq!(entries[0].status, "semantic");
    assert_eq!(entries[0].preview, "reentrancy guard missing");

    assert_eq!(entries[1].key, "plan/step1");
    assert_eq!(entries[1].status, "done");
    assert_eq!(entries[1].preview, "verified");

    let written = append_workspace_blackboard_entry(
        None,
        Some(dir.path()),
        "note/review",
        "Check macOS keychain roundtrip",
    )
    .expect("append bb");
    assert_eq!(written, bb_path);
    let after = load_workspace_blackboard_entries(None, Some(dir.path()));
    assert_eq!(after.len(), 3);
    let note = after
        .iter()
        .find(|e| e.key == "note/review")
        .expect("appended note");
    assert_eq!(note.owner, "user");
    assert_eq!(note.preview, "Check macOS keychain roundtrip");
}

#[test]
fn parse_acp_config_options_supports_config_options_and_models_fallback() {
    // 1. Standard ACP v1 configOptions (Codex ACP shape)
    let codex_caps = json!({
        "configOptions": [{
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": "gpt-6-luna",
            "options": [
                {"value": "gpt-6.2-sol", "name": "6.2 Sol", "description": "Fast coding model"},
                {"value": "gpt-6-luna", "name": "6 Luna", "description": "Fast affordable model"}
            ]
        }]
    });
    let opts = parse_acp_config_options(&codex_caps);
    assert_eq!(opts.len(), 1);
    assert_eq!(opts[0].id, "model");
    assert_eq!(opts[0].current_value.as_deref(), Some("gpt-6-luna"));
    assert_eq!(opts[0].choices.len(), 2);
    assert_eq!(opts[0].choices[0].value, "gpt-6.2-sol");
    assert_eq!(opts[0].choices[0].label, "6.2 Sol");

    // 2. Fallback models.availableModels when configOptions lacks a model entry
    let legacy_caps = json!({
        "models": {
            "currentModelId": "gemini-4-neon",
            "availableModels": [
                {"modelId": "gemini-4-neon", "name": "Gemini 4 Neon"},
                {"modelId": "claude-opus-5-5", "name": "Claude Opus 5.5"}
            ]
        }
    });
    let fallback = parse_acp_config_options(&legacy_caps);
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].current_value.as_deref(), Some("gemini-4-neon"));
    assert_eq!(fallback[0].choices.len(), 2);
    assert_eq!(fallback[0].choices[1].value, "claude-opus-5-5");
}

#[test]
fn parse_node_semver_orders_versions_numerically() {
    let v9 = parse_node_semver("v9.0.0").expect("v9");
    let v24_14 = parse_node_semver("v24.14.0").expect("v24.14");
    let v24_22 = parse_node_semver("24.22.2").expect("24.22.2");
    assert!(v24_22 > v24_14);
    assert!(v24_14 > v9);
}

#[test]
fn resolve_preferred_nvm_bin_honors_default_alias_and_falls_back_to_highest_semver() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let v20 = home.join(".nvm/versions/node/v20.11.0/bin");
    let v24_14 = home.join(".nvm/versions/node/v24.14.0/bin");
    let v24_22 = home.join(".nvm/versions/node/v24.22.2/bin");
    let v9 = home.join(".nvm/versions/node/v9.9.0/bin");
    for dir in [&v20, &v24_14, &v24_22, &v9] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }

    // Without alias/default, picks highest semver (v24.22.2, not lexicographic v9.9.0)
    assert_eq!(resolve_preferred_nvm_bin(home), Some(v24_22.clone()));

    // With alias/default = "24.14.0" (without leading 'v'), honors default alias
    std::fs::create_dir_all(home.join(".nvm/alias")).expect("mkdir alias");
    std::fs::write(home.join(".nvm/alias/default"), "24.14.0\n").expect("write alias");
    assert_eq!(resolve_preferred_nvm_bin(home), Some(v24_14));
}

#[test]
fn build_enriched_gui_path_places_nvm_before_local_bin() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let local_bin = home.join(".local/bin");
    let nvm_bin = home.join(".nvm/versions/node/v24.22.2/bin");
    std::fs::create_dir_all(&local_bin).expect("mkdir local/bin");
    std::fs::create_dir_all(&nvm_bin).expect("mkdir nvm");

    // Case 1: ~/.local/bin already present in inherited PATH -> nvm is inserted right before it
    let inherited_with_local = format!("{}:/usr/bin:/bin", local_bin.display());
    let path1 = build_enriched_gui_path(None, Some(&inherited_with_local), Some(home));
    let parts1: Vec<PathBuf> = std::env::split_paths(&path1).collect();
    let nvm_idx1 = parts1.iter().position(|p| *p == nvm_bin).expect("nvm in path1");
    let local_idx1 = parts1.iter().position(|p| *p == local_bin).expect("local in path1");
    assert!(
        nvm_idx1 < local_idx1,
        "nvm ({nvm_idx1}) must precede ~/.local/bin ({local_idx1}) in {parts1:?}"
    );

    // Case 2: minimal GUI PATH without ~/.local/bin -> nvm is pushed before ~/.local/bin
    let path2 = build_enriched_gui_path(None, Some("/usr/bin:/bin"), Some(home));
    let parts2: Vec<PathBuf> = std::env::split_paths(&path2).collect();
    let nvm_idx2 = parts2.iter().position(|p| *p == nvm_bin).expect("nvm in path2");
    let local_idx2 = parts2.iter().position(|p| *p == local_bin).expect("local in path2");
    assert!(
        nvm_idx2 < local_idx2,
        "nvm ({nvm_idx2}) must precede ~/.local/bin ({local_idx2}) in {parts2:?}"
    );
}
