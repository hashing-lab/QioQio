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
            reasoning_content: None,
            opaque_state: None,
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
    assert_eq!(head, Some(e1_id.clone()));

    // Also verify true single-session undo by `client_msg_id` and rollback before Turn 1 (`None`).
    let mut meta2 = std::collections::BTreeMap::new();
    meta2.insert(
        qioqio_core::USER_INPUT_CLIENT_MSG_ID_KEY.to_owned(),
        serde_json::json!("u-msg-2"),
    );
    let u2 = qioqio_core::EventEnvelope::new(
        Some(e1_id.clone()),
        qioqio_core::AgentId::new(),
        qioqio_core::ExecutorKind::Native,
        qioqio_core::EventPayload::UserInput {
            content: "Second question".to_owned(),
            metadata: meta2,
        },
    );
    rt.block_on(async {
        qioqio_core::EventLog::append(&reopened, u2).await.unwrap();
    });
    drop(reopened);

    let rolled_t2 = rt
        .block_on(rollback_single_session_before_user_message(
            dir.path(),
            "u-msg-2",
            1,
            "Second question",
            Duration::from_millis(500),
        ))
        .expect("rollback before u-msg-2");
    assert!(matches!(rolled_t2, Some(Some(_))));

    let rolled_t1 = rt
        .block_on(rollback_single_session_before_user_message(
            dir.path(),
            "u-legacy-1",
            0,
            "First question",
            Duration::from_millis(500),
        ))
        .expect("rollback before Turn 1");
    assert_eq!(rolled_t1, Some(None));
    let reopened2 = qioqio_core::JsonlTreeEventLog::open(&log_path).expect("reopen 2");
    let head2 = rt
        .block_on(async { qioqio_core::EventLog::head(&reopened2).await })
        .expect("head 2");
    assert_eq!(head2, None, "rolling back Turn 1 must move .head to None");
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

    let full_call = parse_stream_json_line(
        r#"{"type":"tool_call","call_id":"c2","name":"bash","arguments":{"command":"date","_acp_title":"Run date","_acp_kind":"execute"}}"#,
        "t1",
        "turn1",
    )
    .expect("tool_call");
    assert!(matches!(
        full_call,
        LiveTurnEvent::ToolUpdate { entry, .. }
            if entry.id == "c2"
                && entry.kind == ToolKind::Bash
                && entry.title == "Run date"
                && entry.target == "date"
                && entry.status == ToolStatus::Running
    ));

    let planned = parse_stream_json_line(
        r#"{"type":"tool_call_planned","call_id":"c3","name":"bash_pty","arguments":{"command":"forge test --match-contract BridgeLockRootCause -vvv"}}"#,
        "t1",
        "turn1",
    )
    .expect("tool_call_planned");
    assert!(matches!(
        planned,
        LiveTurnEvent::ToolUpdate { entry, .. }
            if entry.id == "c3"
                && entry.kind == ToolKind::Bash
                && entry.target == "forge test --match-contract BridgeLockRootCause -vvv"
                && entry.status == ToolStatus::Running
    ));

    let res = parse_stream_json_line(
        r#"{"type":"tool_result","call_id":"c2","name":"bash","is_error":false,"duration_ms":24,"output":"Tue Dec 8 18:31:18 CST 2026"}"#,
        "t1",
        "turn1",
    )
    .expect("tool_result");
    assert!(matches!(
        res,
        LiveTurnEvent::ToolUpdate { entry, .. }
            if entry.id == "c2"
                && entry.status == ToolStatus::Success
                && entry.duration_ms == 24
                && entry.detail_output == "Tue Dec 8 18:31:18 CST 2026"
    ));

    let done = parse_stream_json_line(
        r#"{"type":"final_result","result":{"final_response":"ALL DONE","total_input_tokens":50,"total_output_tokens":12,"usage":{"input_tokens":50,"output_tokens":12,"cached_tokens":42}}}"#,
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
            cached_tokens: 42,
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

    std::fs::write(
        &bb_path,
        concat!(
            r#"{"op":"write","entry":{"key":"note/review","layer":"working","kind":"hint","value":"Check documentation","author":"user"}}"#,
            "\n",
            r#"{"op":"write","entry":{"key":"obsolete","layer":"core","kind":"fact","value":"outdated"}}"#,
            "\n",
            r#"{"op":"delete","key":"obsolete"}"#,
            "\n"
        ),
    ).expect("write canonical records");
    let after = load_workspace_blackboard_entries(None, Some(dir.path()));
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].key, "note/review");
    assert_eq!(after[0].owner, "user");
    assert_eq!(after[0].preview, "Check documentation");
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

    // Case 2: minimal GUI PATH without ~/.local/bin -> nvm is placed before /usr/bin and ~/.local/bin
    let path2 = build_enriched_gui_path(None, Some("/usr/bin:/bin"), Some(home));
    let parts2: Vec<PathBuf> = std::env::split_paths(&path2).collect();
    let nvm_idx2 = parts2.iter().position(|p| *p == nvm_bin).expect("nvm in path2");
    let local_idx2 = parts2.iter().position(|p| *p == local_bin).expect("local in path2");
    let usr_bin_idx2 = parts2
        .iter()
        .position(|p| p.as_path() == Path::new("/usr/bin"))
        .expect("/usr/bin in path2");
    assert!(
        nvm_idx2 < usr_bin_idx2 && nvm_idx2 < local_idx2,
        "nvm ({nvm_idx2}) must precede /usr/bin ({usr_bin_idx2}) and ~/.local/bin ({local_idx2}) in {parts2:?}"
    );

    // Case 3: inherited PATH already has BOTH ~/.local/bin and nvm, with ~/.local/bin first -> reordered
    let inherited_shadowed = format!("{}:{}:/usr/bin", local_bin.display(), nvm_bin.display());
    let path3 = build_enriched_gui_path(None, Some(&inherited_shadowed), Some(home));
    let parts3: Vec<PathBuf> = std::env::split_paths(&path3).collect();
    let nvm_idx3 = parts3.iter().position(|p| *p == nvm_bin).expect("nvm in path3");
    let local_idx3 = parts3.iter().position(|p| *p == local_bin).expect("local in path3");
    assert!(
        nvm_idx3 < local_idx3,
        "nvm ({nvm_idx3}) must be reordered before ~/.local/bin ({local_idx3}) in {parts3:?}"
    );

    // Case 4: inherited PATH has /usr/local/bin:/usr/bin:/bin (no ~/.local/bin, no .nvm) -> nvm ahead of /usr/local/bin
    let path4 = build_enriched_gui_path(None, Some("/usr/local/bin:/usr/bin:/bin"), Some(home));
    let parts4: Vec<PathBuf> = std::env::split_paths(&path4).collect();
    let nvm_idx4 = parts4.iter().position(|p| *p == nvm_bin).expect("nvm in path4");
    let usr_local_idx4 = parts4
        .iter()
        .position(|p| p.as_path() == Path::new("/usr/local/bin"))
        .expect("/usr/local/bin in path4");
    assert!(
        nvm_idx4 < usr_local_idx4,
        "nvm ({nvm_idx4}) must precede /usr/local/bin ({usr_local_idx4}) in {parts4:?}"
    );

    // Case 5a: exe_dir == ~/.local/bin with .nvm in existing PATH -> nvm promoted ahead of ~/.local/bin
    let path5a = build_enriched_gui_path(
        Some(local_bin.clone()),
        Some(&format!("{}:/usr/bin", nvm_bin.display())),
        Some(home),
    );
    let parts5a: Vec<PathBuf> = std::env::split_paths(&path5a).collect();
    let nvm_idx5a = parts5a.iter().position(|p| *p == nvm_bin).expect("nvm in path5a");
    let local_idx5a = parts5a.iter().position(|p| *p == local_bin).expect("local in path5a");
    assert!(
        nvm_idx5a < local_idx5a,
        "nvm ({nvm_idx5a}) must precede exe_dir ~/.local/bin ({local_idx5a}) in {parts5a:?}"
    );

    // Case 5b: exe_dir == /app/Contents/MacOS -> stays at index 0 ahead of nvm, nvm ahead of /usr/local/bin
    let app_dir = PathBuf::from("/app/Contents/MacOS");
    let path5b = build_enriched_gui_path(
        Some(app_dir.clone()),
        Some("/usr/local/bin:/usr/bin"),
        Some(home),
    );
    let parts5b: Vec<PathBuf> = std::env::split_paths(&path5b).collect();
    assert_eq!(parts5b.first(), Some(&app_dir));
    let nvm_idx5b = parts5b.iter().position(|p| *p == nvm_bin).expect("nvm in path5b");

    // Case 6: ~/.bun/bin and ~/.codebuddy/bin are discovered when present
    let bun_bin = home.join(".bun/bin");
    let cb_bin = home.join(".codebuddy/bin");
    std::fs::create_dir_all(&bun_bin).expect("mkdir bun/bin");
    std::fs::create_dir_all(&cb_bin).expect("mkdir codebuddy/bin");
    let path6 = build_enriched_gui_path(None, Some("/usr/bin:/bin"), Some(home));
    let parts6: Vec<PathBuf> = std::env::split_paths(&path6).collect();
    assert!(parts6.contains(&bun_bin), "expected ~/.bun/bin in {parts6:?}");
    assert!(parts6.contains(&cb_bin), "expected ~/.codebuddy/bin in {parts6:?}");
    let usr_local_idx5b = parts5b
        .iter()
        .position(|p| p.as_path() == Path::new("/usr/local/bin"))
        .expect("/usr/local/bin in path5b");
    assert!(
        nvm_idx5b > 0 && nvm_idx5b < usr_local_idx5b,
        "app_dir must stay at 0 and nvm ({nvm_idx5b}) precede /usr/local/bin ({usr_local_idx5b}) in {parts5b:?}"
    );
}

#[test]
fn stream_json_subagent_call_and_result_extract_role_task_and_summary() {
    let call_line = serde_json::json!({
        "type": "tool_call",
        "call_id": "sub-1",
        "name": "spawn_subagent",
        "arguments": {
            "task": "Inspect auth middleware for expiry handling",
            "roster_role": "hunter",
            "strategy": "static_search",
            "executor": "native"
        }
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry, .. }) =
        parse_stream_json_line(&call_line, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for spawn_subagent call");
    };
    assert_eq!(entry.kind, ToolKind::SubAgent);
    assert_eq!(
        entry.target,
        "hunter: Inspect auth middleware for expiry handling"
    );

    let result_line = serde_json::json!({
        "type": "tool_result",
        "call_id": "sub-1",
        "name": "spawn_subagent",
        "is_error": false,
        "duration_ms": 420,
        "output": serde_json::json!({
            "summary": "Found missing clock skew check in src/auth.rs:42\nDetails follow.",
            "evidence_event_ids": ["ev-1"],
            "file_line_refs": ["src/auth.rs:42"],
            "used_steps": 2,
            "used_tokens": 512,
            "serialized_due_to_429": false,
            "aborted": false
        }).to_string()
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry: res, .. }) =
        parse_stream_json_line(&result_line, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for spawn_subagent result");
    };
    assert_eq!(res.kind, ToolKind::SubAgent);
    assert_eq!(res.status, ToolStatus::Success);
    assert_eq!(res.summary, "Found missing clock skew check in src/auth.rs:42");

    let team_call = serde_json::json!({
        "type": "tool_call",
        "call_id": "team-1",
        "name": "orchestrate_team",
        "arguments": { "goal": "Audit API endpoints" }
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry: team, .. }) =
        parse_stream_json_line(&team_call, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for orchestrate_team");
    };
    assert_eq!(team.kind, ToolKind::SubAgent);
    assert_eq!(team.target, "Audit API endpoints");
}

#[test]
fn parses_stream_json_scenario_update_and_final_result_scenario() {
    let sc_line = r#"{"type":"scenario_update","scenario":"software-dev"}"#;
    let Some(LiveTurnEvent::ScenarioUpdated { scenario_id, .. }) =
        parse_stream_json_line(sc_line, "th-1", "turn-1")
    else {
        panic!("expected ScenarioUpdated for scenario_update event");
    };
    assert_eq!(scenario_id, "software-dev");

    let final_line = r#"{"type":"final_result","scenario":"code-audit","result":{"final_output":"ok"}}"#;
    assert_eq!(
        extract_final_result_scenario(final_line).as_deref(),
        Some("code-audit")
    );
    assert!(matches!(
        parse_stream_json_line(final_line, "th-1", "turn-1"),
        Some(LiveTurnEvent::TurnComplete { .. })
    ));

    let blocked_empty = r#"{"type":"final_result","result":{"final_output":"","verified":false,"termination":{"kind":"blocked","reason":"ACP agent ended without output after permission denial: denied"}}}"#;
    let Some(LiveTurnEvent::TurnError { message, .. }) =
        parse_stream_json_line(blocked_empty, "th-1", "turn-1")
    else {
        panic!("expected TurnError for empty blocked final_result");
    };
    assert!(
        message.contains("permission denial"),
        "expected blocked reason in TurnError, got: {message}"
    );
}

#[test]
fn parses_codebuddy_websearch_and_webfetch_without_undefined_or_duplicate_quotes() {
    // 1. CodeBuddy WebSearch(mode=deep) arrives with `_acp_kind: "fetch"` and `"\"undefined\""` title
    let deep_call = serde_json::json!({
        "type": "tool_call",
        "call_id": "cb-deep-1",
        "name": "WebSearch",
        "arguments": {
            "mode": "deep",
            "task": "Curve StableSwap precision loss remove_liquidity_imbalance",
            "_acp_kind": "fetch",
            "_acp_title": "\"undefined\""
        }
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry: deep, .. }) =
        parse_stream_json_line(&deep_call, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for deep WebSearch");
    };
    assert_eq!(deep.kind, ToolKind::Search);
    assert_eq!(deep.title, "WebSearch");
    assert_eq!(
        deep.target,
        "Curve StableSwap precision loss remove_liquidity_imbalance"
    );

    // 2. Quoted query `_acp_title` duplicating `query` collapses back to canonical `WebSearch`
    let query_call = serde_json::json!({
        "type": "tool_call",
        "call_id": "cb-q-1",
        "name": "WebSearch",
        "arguments": {
            "query": "Swerve.fi swUSD pool drained 2026-12-28 StableSwap",
            "_acp_kind": "fetch",
            "_acp_title": "\"Swerve.fi swUSD pool drained 2026-12-28 StableSwap\""
        }
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry: q, .. }) =
        parse_stream_json_line(&query_call, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for WebSearch");
    };
    assert_eq!(q.kind, ToolKind::Search);
    assert_eq!(q.title, "WebSearch");
    assert_eq!(q.target, "Swerve.fi swUSD pool drained 2026-12-28 StableSwap");

    // 3. Historical log replay where `name` itself was `"\"undefined\""` never displays `"undefined"`
    let legacy_undef = serde_json::json!({
        "type": "tool_call",
        "call_id": "cb-old-1",
        "name": "\"undefined\"",
        "arguments": {
            "mode": "deep",
            "task": "Analyze Swerve.fi swUSD exploit",
            "_acp_kind": "fetch",
            "_acp_title": "\"undefined\""
        }
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry: legacy, .. }) =
        parse_stream_json_line(&legacy_undef, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for legacy undefined WebSearch");
    };
    assert_eq!(legacy.kind, ToolKind::Search);
    assert_eq!(legacy.title, "WebSearch");
    assert_eq!(legacy.target, "Analyze Swerve.fi swUSD exploit");

    // 4. WebFetch extracts URL cleanly
    let fetch_call = serde_json::json!({
        "type": "tool_call",
        "call_id": "cb-fetch-1",
        "name": "WebFetch",
        "arguments": {
            "url": "https://etherscan.io/address/0x123",
            "_acp_kind": "fetch"
        }
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry: wf, .. }) =
        parse_stream_json_line(&fetch_call, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for WebFetch");
    };
    assert_eq!(wf.title, "WebFetch");
    assert_eq!(wf.target, "https://etherscan.io/address/0x123");

    // 5. BudgetExceeded with non-empty partial text MUST still emit TurnError (never silent Completed)
    let budget_with_prose = serde_json::json!({
        "type": "final_result",
        "result": {
            "final_output": "I'll start by checking the harness state...",
            "verified": false,
            "termination": {
                "kind": "budget_exceeded",
                "reason": "max_tokens (300000) exceeded: 335693 tokens used"
            }
        }
    })
    .to_string();
    let Some(LiveTurnEvent::TurnError { message, .. }) =
        parse_stream_json_line(&budget_with_prose, "th-1", "turn-1")
    else {
        panic!("BudgetExceeded with partial text must emit TurnError");
    };
    assert!(message.contains("max_tokens"), "msg={message}");

    // 6. DeferExecuteTool unwrapped MCP call extracts target from `params` and hides wrapper title
    let deferred_switch = serde_json::json!({
        "type": "tool_call",
        "call_id": "cb-def-1",
        "name": "mcp__qioqio-harness__switch_scenario",
        "arguments": {
            "toolName": "mcp__qioqio-harness__switch_scenario",
            "params": { "scenario": "code-audit", "reason": "post-mortem" },
            "_acp_title": "DeferExecuteTool",
            "_acp_kind": "other"
        }
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry: sw, .. }) =
        parse_stream_json_line(&deferred_switch, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for deferred switch_scenario");
    };
    assert_eq!(sw.title, "mcp__qioqio-harness__switch_scenario");
    assert_eq!(sw.target, "code-audit");

    // 7. Multiline backticked Bash _acp_title collapses to a clean single line without backticks
    let ml_bash = serde_json::json!({
        "type": "tool_call",
        "call_id": "cb-bash-1",
        "name": "Bash",
        "arguments": {
            "command": "python3 - <<'EOF'\nimport json\nprint(1)\nEOF",
            "_acp_title": "`python3 - <<'EOF'\nimport json\nprint(1)\nEOF`",
            "_acp_kind": "execute"
        }
    })
    .to_string();
    let Some(LiveTurnEvent::ToolUpdate { entry: bash, .. }) =
        parse_stream_json_line(&ml_bash, "th-1", "turn-1")
    else {
        panic!("expected ToolUpdate for multiline Bash");
    };
    assert!(!bash.title.contains('`'), "title must strip backticks: {:?}", bash.title);
    assert!(!bash.title.contains('\n'), "title must be single line: {:?}", bash.title);
    assert!(bash.title.starts_with("python3 - <<'EOF'"), "title={:?}", bash.title);
}

#[test]
fn parse_codebuddy_acp_model_meta_usage_and_lineage_projection() {
    // 1. CodeBuddy session/new carries both configOptions and models.availableModels[]._meta
    let caps = serde_json::json!({
        "configOptions": [
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "currentValue": "hy4.1-flash",
                "options": [
                    { "value": "hy4.1-flash", "name": "Hy4.1 flash" }
                ]
            },
            {
                "id": "context_window",
                "name": "Context Window",
                "currentValue": "300000",
                "options": [
                    { "value": "300000", "name": "300K" },
                    { "value": "600000", "name": "600K" },
                    { "value": "960000", "name": "960K" }
                ]
            },
            {
                "id": "multitask",
                "name": "Multitask",
                "type": "boolean",
                "currentValue": false
            }
        ],
        "models": {
            "currentModelId": "hy4.1-flash",
            "availableModels": [
                {
                    "modelId": "hy4.1-flash",
                    "name": "Hy4.1 flash",
                    "_meta": {
                        "defaultContextWindow": 300000,
                        "maxInputTokens": 960000,
                        "contextWindowOptions": [
                            { "value": "300000", "name": "300K" },
                            { "value": "600000", "name": "600K" },
                            { "value": "960000", "name": "960K" }
                        ],
                        "effortOptions": ["low", "medium", "high"]
                    }
                }
            ]
        }
    });
    let parsed = parse_acp_config_options(&caps);
    let model_opt = parsed.iter().find(|o| o.id == "model").expect("model option");
    let meta = model_opt.choices[0].meta.as_ref().expect("model _meta");
    assert_eq!(meta.default_context_window, Some(300_000));
    assert_eq!(meta.max_input_tokens, Some(960_000));
    assert_eq!(meta.context_window_options.len(), 3);
    assert_eq!(meta.effort_options, vec!["low", "medium", "high"]);
    let mt_opt = parsed.iter().find(|o| o.id == "multitask").expect("multitask bool");
    assert_eq!(mt_opt.current_value.as_deref(), Some("false"));

    // 2. stream-json `acp_usage` decodes to `LiveTurnEvent::ContextUsage`
    let line = serde_json::json!({
        "type": "acp_usage",
        "executor_id": "codebuddy",
        "usage": {
            "used": 58472,
            "size": 300000,
            "context_used": 58472,
            "is_provider_usage": true,
            "cumulative": false,
            "input_tokens": 58472,
            "output_tokens": 2100,
            "cached_tokens": 12000,
            "usage_by_category": {
                "systemPrompt": 12000,
                "conversation": 34000,
                "tools": 9000,
                "mcp": 2472,
                "skills": 1000,
                "version": 1
            }
        }
    })
    .to_string();
    let Some(LiveTurnEvent::ContextUsage {
        used_tokens,
        limit_tokens,
        input_tokens,
        output_tokens,
        cached_tokens,
        is_provider_usage,
        is_cumulative,
        usage_by_category,
        ..
    }) = parse_stream_json_line(&line, "th-cb", "turn-1")
    else {
        panic!("expected ContextUsage event");
    };
    assert_eq!(used_tokens, Some(58_472));
    assert_eq!(limit_tokens, Some(300_000));
    assert_eq!(input_tokens, 58_472);
    assert_eq!(output_tokens, 2_100);
    assert_eq!(cached_tokens, 12_000);
    assert!(is_provider_usage);
    assert_eq!(is_cumulative, Some(false));
    assert_eq!(usage_by_category[0], ("systemPrompt".to_owned(), 12_000));
    assert!(!usage_by_category.iter().any(|(k, _)| k == "version"));

    // 3. `read_session_lineage_projection` recovers ACP `stream: "usage"` from events.jsonl
    let tmp = tempfile::tempdir().expect("tempdir");
    let log_path = tmp.path().join("events.jsonl");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    rt.block_on(async {
        use qioqio_core::{AgentId, EventEnvelope, EventLog as _, EventPayload, ExecutorKind, JsonlTreeEventLog};
        let log = JsonlTreeEventLog::open(&log_path).expect("open log");
        let e1 = EventEnvelope::new(
            None,
            AgentId::new(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "analyze swerve".into(),
                metadata: std::collections::BTreeMap::new(),
            },
        );
        let h1 = log.append(e1).await.expect("append user");
        let e2 = EventEnvelope::new(
            Some(h1),
            AgentId::new(),
            ExecutorKind::Acp {
                adapter: "codebuddy".into(),
            },
            EventPayload::ExternalAgentOutput {
                executor_id: "codebuddy".into(),
                stream: "usage".into(),
                content: serde_json::json!({
                    "used": 64200,
                    "size": 300000,
                    "context_used": 64200,
                    "is_provider_usage": true,
                    "input_tokens": 64200,
                    "output_tokens": 1800,
                    "usage_by_category": {
                        "systemPrompt": 14000,
                        "conversation": 50200
                    }
                })
                .to_string(),
                is_final: false,
            },
        );
        let h2 = log.append(e2).await.expect("append usage");
        // ACP summary ModelResponse carries cumulative multi-step input_tokens (must stay in
        // `last_turn_input_tokens` and NEVER overwrite single-request `last_request_input_tokens`
        // or `active_context_tokens_est`).
        let e3 = EventEnvelope::new(
            Some(h2),
            AgentId::new(),
            ExecutorKind::Acp {
                adapter: "codebuddy".into(),
            },
            EventPayload::ModelResponse {
                model: "hy4.1-flash".into(),
                content: "Post-mortem report".into(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: qioqio_core::TokenUsage {
                    input_tokens: 5_037_912,
                    output_tokens: 63_007,
                    cached_tokens: 4_907_264,
                    cache_creation_tokens: 0,
                    reasoning_tokens: 33_894,
                },
                finish_reason: qioqio_core::FinishReason::Stop,
                opaque_state: None,
            },
        );
        let h3 = log.append(e3).await.expect("append acp summary model response");
        log.set_head(Some(h3)).await.expect("set head");
    });

    let proj = read_session_lineage_projection(&rt, tmp.path()).expect("projection");
    assert_eq!(proj.active_context_tokens_est, Some(64_200));
    assert_eq!(proj.reported_context_limit_tokens, Some(300_000));
    assert_eq!(proj.last_request_input_tokens, Some(64_200));
    assert_eq!(proj.last_turn_input_tokens, Some(5_037_912));
    assert_eq!(
        proj.usage_by_category,
        vec![("systemPrompt".to_owned(), 14_000), ("conversation".to_owned(), 50_200)]
    );
}
