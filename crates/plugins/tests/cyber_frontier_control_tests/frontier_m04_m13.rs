//! `M04::FrontierMatrix`, 3-strike circuit breaker, isomorphic subtree damping,
//! lease invalidation, `M13` HTML dehydration + anti-labyrinth decoy tagging,
//! and `M01` deterministic code surface seeding tests.

use std::sync::Arc;

use qioqio_core::{
    AgentId, AgentRunOutcome, BlackboardStore, BudgetLimits, ChatMessage, DefaultSessionState,
    EventLog, ExecutorKind, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog,
    ModelHookContext, PluginManager, RunTermination, SessionId, SessionState, TaskId, TokenUsage,
    ToolCallId, ToolCallNext, ToolCallSpec, ToolOutput, ToolRegistry,
};
use qioqio_plugins::m01_exact_search::surface_seed::seed_code_surfaces;
use qioqio_plugins::m14_frontier_ledger::{
    AssetLeaseRecord, AssetStatus, DECOY_FLOOR, FrontierCellState, FrontierCellUpdate,
    FrontierLedgerConfig, FrontierLedgerPlugin, FrontierMatrix, FrontierUpdateKind,
    ISOMORPHIC_DAMPING_FACTOR, load_active_assets, observe_prefix_response, register_asset_lease,
};
use qioqio_plugins::m13_output_compressor::{OutputCompressorConfig, OutputCompressorPlugin};
use serde_json::json;
use tempfile::TempDir;

use crate::{append_tool_result_event, make_asset, make_plugin_ctx, make_tool_ctx};

#[tokio::test]
async fn m04_frontier_orthogonal_coverage_auto_reopen_env_error_and_lease_invalidation() {
    let ws = TempDir::new().unwrap();
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let author = AgentId::from_string("main");

    // 1. Seed orthogonal dimensions on the same surface.
    FrontierMatrix::upsert_cell(bb.as_ref(), "POST /api/export", "auth:role_a", 1.0, false, &author)
        .await
        .unwrap();
    FrontierMatrix::upsert_cell(bb.as_ref(), "POST /api/export", "auth:role_b", 1.0, false, &author)
        .await
        .unwrap();

    // 2. role_a gets 403 -> ScopedTried(scope="role:user_a"); role_b MUST remain Uncovered.
    let ev_403 = append_tool_result_event(
        &log,
        "bash_pty",
        "HTTP/1.1 403 Forbidden\n{\"error\":\"insufficient role\"}",
        false,
    )
    .await;
    let upd = FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /api/export",
            "auth:role_a",
            FrontierUpdateKind::ScopedTried,
            ev_403,
            author.clone(),
        )
        .with_scope("role:user_a"),
        3,
    )
    .await
    .unwrap();
    assert!(!upd.downgraded_to_env_error);
    assert!(matches!(
        upd.cell.state,
        FrontierCellState::ScopedTried { ref scopes, attempts: 1, .. }
            if scopes.contains("role:user_a")
    ));

    let role_b = FrontierMatrix::get_cell(bb.as_ref(), "POST /api/export", "auth:role_b")
        .await
        .unwrap()
        .expect("role_b cell exists");
    assert_eq!(
        role_b.state,
        FrontierCellState::Uncovered,
        "marking role_a ScopedTried must never mark role_b covered"
    );

    // 3. Transport timeout/reset evidence forces EnvError instead of HardClosed.
    let ev_timeout = append_tool_result_event(
        &log,
        "bash_pty",
        "curl: (28) Operation timed out after 5000 milliseconds (ETIMEDOUT)",
        true,
    )
    .await;
    let timeout_upd = FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "POST /api/export",
            "auth:role_b",
            FrontierUpdateKind::HardClosed,
            ev_timeout,
            author.clone(),
        ),
        3,
    )
    .await
    .unwrap();
    assert!(timeout_upd.downgraded_to_env_error);
    assert!(matches!(
        timeout_upd.cell.state,
        FrontierCellState::EnvError { retries: 1, .. }
    ));

    // 4. Mount M14 plugin with FrontierMatrix + Lease Invalidation enabled.
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig {
            circuit_breaker_strikes: 3,
            enable_lease_invalidation: true,
            isomorphic_damping_threshold: 5,
            ..FrontierLedgerConfig::default()
        },
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
    ));
    let mut reg = ToolRegistry::new();
    let pm = PluginManager::new(3);
    pm.mount(Arc::clone(&m14) as Arc<dyn HarnessPlugin>, &mut reg)
        .unwrap();

    // Register active JWT lease and verify 401 Unauthorized marks it Stale via wrap_tool_call.
    let ev_login = append_tool_result_event(
        &log,
        "bash_pty",
        "HTTP/1.1 200 OK\nSet-Cookie: session=tok_old_111",
        false,
    )
    .await;
    register_asset_lease(
        bb.as_ref(),
        make_asset(
            "asset-jwt-old",
            "jwt",
            "Bearer tok_old_111",
            "api.ctf.local",
            AssetStatus::Active,
            Some(ev_login.clone()),
        ),
        &author,
    )
    .await
    .unwrap();
    assert_eq!(load_active_assets(bb.as_ref()).await.unwrap().len(), 1);

    let pctx = make_plugin_ctx(
        ws.path(),
        sid.clone(),
        Arc::clone(&session),
        Arc::clone(&log) as Arc<dyn EventLog>,
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
        "cyber",
    );
    let tctx = make_tool_ctx(ws.path(), sid.clone());
    let call_401 = ToolCallSpec {
        call_id: ToolCallId::from_string("c-401"),
        name: "bash_pty".to_owned(),
        arguments: json!({ "command": "curl -H 'Authorization: Bearer tok_old_111' http://api.ctf.local/export" }),
        opaque_state: None,
    };
    let _ = m14
        .wrap_tool_call(
            &pctx,
            &tctx,
            call_401,
            ToolCallNext::new(|_| {
                Box::pin(async {
                    Ok(ToolOutput::ok(
                        "HTTP/1.1 401 Unauthorized\n{\"error\":\"token expired\"}",
                    ))
                })
            }),
        )
        .await
        .unwrap();
    assert!(
        load_active_assets(bb.as_ref()).await.unwrap().is_empty(),
        "401 Unauthorized must atomically mark old token lease Stale"
    );

    // 5. Write a new credential Verified Fact through M14's frontier_record_evidence hook
    //    (with `supersedes`) -> auto-reopens `role_a` ScopedTried -> ReopenCandidate, and
    //    triggers cross-branch synthesis signal on next turn.
    let res = m14
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec {
                call_id: ToolCallId::from_string("c-evw"),
                name: "frontier_record_evidence".to_owned(),
                arguments: json!({
                    "kind": "verified_fact",
                    "key": "auth/admin_jwt",
                    "target_surface": "POST /api/export",
                    "value": { "token": "Bearer tok_admin_222", "role": "admin" },
                    "evidence_event_id": ev_login,
                    "supersedes": ["frontier/asset/asset-jwt-old"]
                }),
                opaque_state: None,
            },
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unused")) })),
        )
        .await
        .unwrap();
    assert!(!res.is_error, "frontier_record_evidence failed: {}", res.content);

    let role_a_after = FrontierMatrix::get_cell(bb.as_ref(), "POST /api/export", "auth:role_a")
        .await
        .unwrap()
        .expect("role_a exists");
    assert!(
        matches!(role_a_after.state, FrontierCellState::ReopenCandidate { .. }),
        "new credential Verified Fact must auto-reopen ScopedTried cell, got {:?}",
        role_a_after.state
    );

    let mut outcome = AgentRunOutcome {
        task_id: TaskId::new(),
        agent_id: AgentId::from_string("main"),
        executor_kind: ExecutorKind::Native,
        final_output: "wave done".to_owned(),
        steps: 1,
        usage: TokenUsage::default(),
        head_event_id: None,
        verified: false,
        termination: RunTermination::Completed,
    };
    m14.after_agent(&pctx, &mut outcome).await.unwrap();

    let static_prefix = "STATIC_PREFIX_MUST_NOT_CHANGE";
    let mut messages = vec![ChatMessage::user("next turn")];
    let tools = reg.all_specs();
    let mut visible_mask = None;
    let mut model_ctx = ModelHookContext {
        role: "planner",
        step: 1,
        static_system_prefix: static_prefix,
        messages: &mut messages,
        tools: &tools,
        visible_tool_mask: &mut visible_mask,
        pinned_constraints: &[],
    };
    m14.before_model(&pctx, &mut model_ctx).await.unwrap();
    let joined = messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("[M14 +1 verified evidence: run cross-branch synthesis check]"),
        "expected cross-branch synthesis footer, got: {joined}"
    );
    assert!(
        !joined.contains("tok_old_111"),
        "stale token must be excluded from active blackboard projection"
    );
    assert_eq!(
        AssetStatus::Stale,
        serde_json::from_value::<AssetLeaseRecord>(
            bb.read("frontier/asset/asset-jwt-old")
                .await
                .unwrap()
                .unwrap()
                .value
        )
        .unwrap()
        .status
    );
}

#[tokio::test]
async fn m04_three_strike_circuit_breaker_isomorphic_damping_and_m13_anti_labyrinth_decoy() {
    let ws = TempDir::new().unwrap();
    let sid = SessionId::new();
    let log = Arc::new(InMemoryEventLog::new());
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log) as Arc<dyn EventLog>,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let author = AgentId::from_string("main");

    // 1. 3-strike circuit breaker on same (surface_key, dimension) with 0 new facts.
    FrontierMatrix::upsert_cell(bb.as_ref(), "GET /api/search", "sqli", 1.0, false, &author)
        .await
        .unwrap();
    for attempt in 1..=3 {
        let ev = append_tool_result_event(
            &log,
            "bash_pty",
            &format!("HTTP/1.1 200 OK attempt {attempt} no error"),
            false,
        )
        .await;
        let res = FrontierMatrix::record_cell_result(
            bb.as_ref(),
            Some(log.as_ref()),
            FrontierCellUpdate::new(
                "GET /api/search",
                "sqli",
                FrontierUpdateKind::ScopedTried,
                ev,
                author.clone(),
            )
            .with_scope(format!("payload_v{attempt}")),
            3,
        )
        .await
        .unwrap();
        if attempt < 3 {
            assert!(!res.cell.circuit_broken);
        } else {
            assert!(
                res.cell.circuit_broken,
                "3rd consecutive fruitless strike must trip circuit breaker"
            );
        }
    }
    assert!(
        FrontierMatrix::pop_top_k(bb.as_ref(), 3, &author)
            .await
            .unwrap()
            .is_empty(),
        "circuit-broken branch must never be dispatched again"
    );

    // 2. Isomorphic subtree damping: >= 5 identical skeleton hashes under `/maze` -> 0.1x weight.
    FrontierMatrix::upsert_cell(bb.as_ref(), "GET /maze/room-99", "auth", 1.0, false, &author)
        .await
        .unwrap();
    FrontierMatrix::upsert_cell(bb.as_ref(), "GET /real/checkout", "auth", 0.9, false, &author)
        .await
        .unwrap();
    for _ in 0..5 {
        let _ = observe_prefix_response(bb.as_ref(), "/maze", "skel-deadbeef", false, 5, &author)
            .await
            .unwrap();
    }
    let rec = observe_prefix_response(bb.as_ref(), "/maze", "skel-deadbeef", false, 5, &author)
        .await
        .unwrap();
    assert!(rec.damped);
    assert!(
        (rec.weight_multiplier - ISOMORPHIC_DAMPING_FACTOR).abs() < 1e-6,
        "expected 0.1x damping multiplier, got {}",
        rec.weight_multiplier
    );

    // Pop 1 cell: `/real/checkout` (0.9) MUST beat damped `/maze/room-99` (1.0 * 0.1 = 0.1).
    let top1 = FrontierMatrix::pop_top_k(bb.as_ref(), 1, &author)
        .await
        .unwrap();
    assert_eq!(top1.len(), 1);
    assert_eq!(top1[0].surface_key, "GET /real/checkout");

    // 3. M13 passive HTTP/HTML dehydration + anti-labyrinth decoy tagging + FrontierMatrix feed.
    let m13 = OutputCompressorPlugin::new(
        OutputCompressorConfig::default()
            .with_http_dom_strip(true)
            .with_min_compress_bytes(64)
            .with_min_spill_bytes(200),
    );
    let pctx = make_plugin_ctx(
        ws.path(),
        sid.clone(),
        Arc::clone(&session),
        Arc::clone(&log) as Arc<dyn EventLog>,
        Arc::clone(&bb) as Arc<dyn BlackboardStore>,
        "cyber",
    );
    let tctx = make_tool_ctx(ws.path(), sid.clone());
    let big_bundle = "var chunk = '".to_owned() + &"x".repeat(600) + "';";
    let html_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nSet-Cookie: sid=abc\r\nX-Powered-By: Express\r\n\r\n\
         <html><head>\
           <title>Portal</title>\
           <link rel=\"alternate\" href=\"/trap/head-labyrinth-only\">\
         </head><body>\
           <svg viewBox=\"0 0 100 100\"><path d=\"M0 0 L100 100\"/></svg>\
           <script>{big_bundle}</script>\
           <!-- /trap/comment-only-bait -->\
           <div style=\"display:none\"><a href=\"/trap/hidden-dom-only\">hidden</a></div>\
           <h1>Merchant Billing</h1>\
           <form method=\"POST\" action=\"/api/transfer\"><input name=\"amount\"/></form>\
           <a href=\"/api/orders\">Orders</a>\
         </body></html>"
    );
    let out = m13
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec {
                call_id: ToolCallId::from_string("c-http"),
                name: "bash_pty".to_owned(),
                arguments: json!({ "command": "curl -i http://app.ctf.local/dashboard" }),
                opaque_state: None,
            },
            ToolCallNext::new(move |_| {
                let body = html_resp.clone();
                Box::pin(async move { Ok(ToolOutput::ok(body)) })
            }),
        )
        .await
        .unwrap();

    assert!(out.content.contains("[HTTP 200]"), "got: {}", out.content);
    assert!(out.content.contains("/api/transfer"));
    assert!(out.content.contains("/api/orders"));
    assert!(!out.content.contains("<svg"), "inline SVG must be stripped");
    assert!(
        !out.content.contains(&"x".repeat(200)),
        "bundled JS blob must be stripped"
    );
    assert!(
        out.content.contains("[LOW_TRUST_DECOY_CANDIDATE]"),
        "head/comment/hidden-only traps must be annotated as LOW_TRUST_DECOY_CANDIDATE: {}",
        out.content
    );
    assert!(
        out.content.contains(".qioqio/spills"),
        "raw HTTP response should still spill to .spills/: {}",
        out.content
    );

    let cells = FrontierMatrix::load_all(bb.as_ref()).await.unwrap();
    let decoy_cell = cells
        .iter()
        .find(|c| c.surface_key.contains("/trap/head-labyrinth-only"))
        .expect("head alternate link upserted into FrontierMatrix");
    assert!(decoy_cell.is_decoy_candidate);
    assert!((decoy_cell.base_priority - DECOY_FLOOR).abs() < 1e-6);

    let real_cell = cells
        .iter()
        .find(|c| c.surface_key.contains("/api/transfer"))
        .expect("visible form route upserted into FrontierMatrix");
    assert!(!real_cell.is_decoy_candidate);
    assert!(real_cell.base_priority > decoy_cell.base_priority);

    // 4. M01 deterministic code surface seeding into FrontierMatrix.
    std::fs::write(
        ws.path().join("Vault.sol"),
        "contract Vault {\n  function withdraw(uint256 amount) external {\n  }\n}\n",
    )
    .unwrap();
    let seed_rep = seed_code_surfaces(bb.as_ref(), ws.path(), 32, &author)
        .await
        .unwrap();
    assert!(seed_rep.surfaces_discovered >= 1);
    assert!(seed_rep.cells_created >= 1);
    let vault_cell = FrontierMatrix::get_cell(bb.as_ref(), "Vault.sol::withdraw", "access_control")
        .await
        .unwrap();
    assert!(
        vault_cell.is_some(),
        "seed_code_surfaces should register Vault.sol::withdraw::access_control"
    );
}

#[test]
fn m13_extracts_target_origin_and_probe_slice_includes_origin_and_facts() {
    use chrono::Utc;
    use qioqio_plugins::m14_frontier_ledger::governance::{AssetLeaseRecord, AssetStatus};
    use qioqio_plugins::m14_frontier_ledger::matrix::{FrontierCell, FrontierCellState};
    use qioqio_plugins::m11_multi_agent_orchestrator::frontier_pump::render_probe_slice_prompt_with_facts;
    use qioqio_plugins::m13_output_compressor::dehydrate_http_html;

    let raw = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html><body><a href=\"/admin\">Admin</a></body></html>";
    let res = dehydrate_http_html(raw, Some("curl -s -i http://10.0.189.8:8080/login.php"));
    assert_eq!(res.request_origin.as_deref(), Some("http://10.0.189.8:8080"));

    let cell = FrontierCell {
        cell_key: "frontier/cell/get-admin-auth-unauth".to_owned(),
        surface_key: "GET /admin".to_owned(),
        dimension: "auth:unauth".to_owned(),
        path_prefix: "/admin".to_owned(),
        state: FrontierCellState::Uncovered,
        base_priority: 1.0,
        is_decoy_candidate: false,
        trust: qioqio_plugins::m14_frontier_ledger::FrontierTrust::Confirmed,
        consecutive_scoped_strikes: 0,
        zero_gain_streak: 0,
        circuit_broken: false,
        circuit_break_reason: None,
        last_fact_version: None,
        evidence_event_id: None,
        meta: None,
        tried_scopes: Vec::new(),
        reopen_reason: None,
        canonical_dimension: None,
        intent_tags: Default::default(),
        sub_anchors: Default::default(),
        linked_evidence_ids: Default::default(),
        wait_condition: Default::default(),
        priority_tier: None,
        active_boosts: Vec::new(),
        created_at_version: 0,
        reopened_at_version: 0,
        reopen_count: 0,
        closure_proof: Default::default(),
        closure_origin: Default::default(),
        closed_at_version: 0,
        last_priority_breakdown: None,
        ledger_version: 0,
        updated_at: Utc::now(),
    };
    let assets = vec![AssetLeaseRecord {
        id: "target-origin-12345678".to_owned(),
        kind: "target_origin".to_owned(),
        lease_kind: None,
        handle: "http://10.0.189.8:8080".to_owned(),
        target: Some("http://10.0.189.8:8080".to_owned()),
        status: AssetStatus::Active,
        pid: None,
        local_listen_addr: None,
        evidence_event_id: None,
        superseded_by: None,
        invalidated_reason: None,
        expires_at: None,
        refresh_artifact_id: None,
        verify_cmd: None,
        last_verified_at: None,
        notes: None,
        ledger_version: 0,
        updated_at: Utc::now(),
    }];
    let facts = vec!["cred/employee: {\"user\":\"emp\"}".to_owned()];
    let slice = render_probe_slice_prompt_with_facts(&cell, &assets, &facts, &[], 6);
    assert!(slice.contains("target_origin"), "slice missing target_origin:\n{slice}");
    assert!(slice.contains("http://10.0.189.8:8080"), "slice missing origin URL:\n{slice}");
    assert!(slice.contains("verified_evidence:"), "slice missing verified_evidence:\n{slice}");
    assert!(slice.contains("cred/employee"), "slice missing core fact:\n{slice}");
}

#[test]
fn m13_skips_non_html_and_mixed_stdout_and_normalizes_target_origin() {
    use qioqio_plugins::m13_output_compressor::{dehydrate_http_html, looks_like_http_or_html};

    let s3_xml = "HTTP/1.1 200 OK\r\nContent-Type: application/xml; charset=utf-8\r\n\r\n<?xml version=\"1.0\"?><ListBucketResult><Contents><Key>flag.txt</Key></Contents></ListBucketResult>";
    assert!(!looks_like_http_or_html(s3_xml));

    let json_api = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"service\":\"hugegraph\",\"version\":\"1.0\"}";
    assert!(!looks_like_http_or_html(json_api));

    let mixed_stdout = "===RAW php filter===\nerror\n===HTML===\n<!DOCTYPE html><html><body>hi</body></html>";
    assert!(!looks_like_http_or_html(mixed_stdout));

    let real_html = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<!DOCTYPE html><html><body><a href=\"/admin\">Admin</a></body></html>";
    assert!(looks_like_http_or_html(real_html));
    let redirect = "HTTP/1.1 302 Found\r\nLocation: /login.php\r\nContent-Length: 0\r\n\r\n";
    assert!(looks_like_http_or_html(redirect));

    let res_http80 = dehydrate_http_html(
        real_html,
        Some("curl -s -A 'Mozilla/5.0 (+https://www.google.com/bot.html)' -H 'Referer: https://evil.example/' http://10.0.189.8:80/login.php"),
    );
    assert_eq!(res_http80.request_origin.as_deref(), Some("http://10.0.189.8"));
    let res_https443 = dehydrate_http_html(real_html, Some("curl -s https://target.local:443/app"));
    assert_eq!(res_https443.request_origin.as_deref(), Some("https://target.local"));
}

#[test]
fn m13_resolves_relative_links_forms_query_links_and_script_src() {
    use qioqio_plugins::m13_output_compressor::dehydrate_http_html;

    let portal_html = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Type: text/html; charset=UTF-8\r\n\r\n",
        "<!DOCTYPE html><html><head><title>Portal</title></head><body>",
        "<nav>",
        "<a href=\"services.php\">Services</a>",
        "<a href=\"./about.php\">About</a>",
        "<a href=\"../api/status\">Status</a>",
        "<a href=\"?lang=en\">English</a>",
        "<a href=\"https://external.example.com/out\">External</a>",
        "</nav>",
        "<form method=\"POST\" action=\"\"><input name=\"user\"><input name=\"pass\"></form>",
        "<script src=\"js/main.js\"></script>",
        "<script src=\"https://cdn.example.net/lib.js\"></script>",
        "</body></html>"
    );
    let res = dehydrate_http_html(
        portal_html,
        Some("curl -s -i http://10.0.189.8/portal/index.php"),
    );
    let routes: Vec<&str> = res
        .discovered_surfaces
        .iter()
        .map(|s| s.surface_key.as_str())
        .collect();
    assert!(routes.contains(&"GET /portal/services.php"), "routes={routes:?}");
    assert!(routes.contains(&"GET /portal/about.php"), "routes={routes:?}");
    assert!(routes.contains(&"GET /api/status"), "routes={routes:?}");
    assert!(
        routes.contains(&"GET /portal/index.php?lang=en"),
        "routes={routes:?}"
    );
    assert!(
        routes.contains(&"POST /portal/index.php"),
        "empty form action should inherit request_path; routes={routes:?}"
    );
    assert!(
        !routes.iter().any(|r| r.contains("/out") || r.contains("external")),
        "cross-origin anchor must not pollute FrontierMatrix; routes={routes:?}"
    );
    assert!(
        res.dehydrated_text.contains("Scripts: /portal/js/main.js"),
        "dehydrated text missing same-origin script src:\n{}",
        res.dehydrated_text
    );
    assert!(
        !res.dehydrated_text.contains("lib.js"),
        "cross-origin CDN script should be excluded:\n{}",
        res.dehydrated_text
    );
}

#[tokio::test]
async fn qioqio_frontier_sink_end_to_end_ingestion_trust_gating_and_damping_exemption() {
    use std::collections::BTreeMap;

    use qioqio_core::{
        EventEnvelope, EventLog, EventPayload, HookDecision, PluginContext, StopContext,
        ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    };
    use qioqio_plugins::m14_frontier_ledger::{
        FRONTIER_SINK_ENV_VAR, FrontierCellUpdate, FrontierLedgerConfig, FrontierLedgerPlugin,
        FrontierMatrix, FrontierTrust, FrontierUpdateKind, load_prefix_damping_map,
        observe_prefix_response,
    };
    use qioqio_plugins::m07_deterministic_verifier::{
        DeterministicVerifierConfig, DeterministicVerifierOptions, DeterministicVerifierPlugin,
    };
    use serde_json::json;

    let ws = TempDir::new().unwrap();
    let sink_file = ws.path().join("frontier_sink.jsonl");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let author = AgentId::from_string("planner");
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: author.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: session.clone(),
        event_log: log.clone(),
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut tctx = ToolContext::new(pctx.session_id.clone(), author.clone(), ws.path().to_path_buf());
    tctx.env.insert(
        FRONTIER_SINK_ENV_VAR.to_owned(),
        sink_file.display().to_string(),
    );

    let m14 = FrontierLedgerPlugin::new(FrontierLedgerConfig::default(), Arc::clone(&bb));

    // 1. Subprocess appends confirmed, inferred, isolated_noise, and malformed lines to $QIOQIO_FRONTIER_SINK.
    let sink_for_tool = sink_file.clone();
    let out1 = m14
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("call-sink-1"),
                "bash_pty",
                json!({"command": "probe >> $QIOQIO_FRONTIER_SINK"}),
            ),
            ToolCallNext::new(move |_| {
                let p = sink_for_tool.clone();
                Box::pin(async move {
                    std::fs::write(
                        &p,
                        concat!(
                            "{\"uri\":\"GET /api/orders\",\"dims\":[\"auth:unauth\"],\"trust\":\"confirmed\",\"meta\":{\"src\":\"live\"}}\n",
                            "not valid json at all\n",
                            "{\"uri\":\"GET /api/inferred_beta\",\"dims\":[\"auth:unauth\"],\"trust\":\"inferred\"}\n",
                            "{\"uri\":\"GET /comment/trap\",\"dims\":[\"auth:unauth\"],\"trust\":\"isolated_noise\"}\n",
                        ),
                    )
                    .unwrap();
                    Ok(ToolOutput::ok("probed ok"))
                })
            }),
        )
        .await
        .unwrap();
    assert!(!out1.is_error, "malformed sink line must never break tool output");
    assert_eq!(out1.metadata.get("m14_frontier_sink_created"), Some(&json!(3)));

    let c_conf = FrontierMatrix::get_cell(bb.as_ref(), "GET /api/orders", "auth:unauth")
        .await
        .unwrap()
        .expect("confirmed cell");
    assert_eq!(c_conf.trust, FrontierTrust::Confirmed);
    assert_eq!(c_conf.evidence_event_id.as_deref(), Some("call-sink-1"));
    assert!(c_conf.is_high_priority_remaining());

    let c_inf = FrontierMatrix::get_cell(bb.as_ref(), "GET /api/inferred_beta", "auth:unauth")
        .await
        .unwrap()
        .expect("inferred cell");
    assert_eq!(c_inf.trust, FrontierTrust::Inferred);
    assert!(!c_inf.is_high_priority_remaining(), "Inferred must never block M07 stop gate");

    let c_noise = FrontierMatrix::get_cell(bb.as_ref(), "GET /comment/trap", "auth:unauth")
        .await
        .unwrap()
        .expect("isolated_noise cell");
    assert_eq!(c_noise.trust, FrontierTrust::IsolatedNoise);
    assert!(c_noise.is_decoy_candidate);
    assert!(!c_noise.is_high_priority_remaining());

    // 2. Second tool call only ingests newly appended bytes (byte-offset cursor).
    let out2 = m14
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("call-sink-2"),
                "bash_pty",
                json!({"command": "echo noop"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("noop")) })),
        )
        .await
        .unwrap();
    assert!(!out2.metadata.contains_key("m14_frontier_sink_created"));

    // 3. M07::on_stop BLOCKS while Confirmed cell is uncovered.
    let m07 = DeterministicVerifierPlugin::new(DeterministicVerifierConfig {
        run_stop_without_writes: true,
        ..DeterministicVerifierConfig::default()
    })
    .with_options(
        DeterministicVerifierOptions::default()
            .with_enforce_frontier_completeness(true)
            .with_target_flags(0),
    );
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: Some("Summary of recon.".to_owned()),
        last_head_event_id: log.head().await.unwrap(),
        work_dir: ws.path().to_path_buf(),
        diagnostics: Vec::new(),
    };
    let blocked = m07.on_stop(&pctx, &stop_ctx).await.unwrap();
    assert!(
        matches!(blocked, HookDecision::Retry { .. } | HookDecision::Block { .. }),
        "M07::on_stop must block while Confirmed cell remains uncovered: {blocked:?}"
    );

    // 4. Close ONLY the Confirmed cell -> Inferred & IsolatedNoise remain Uncovered -> M07 ALLOWS stop!
    let ev_close = session
        .append_event(EventEnvelope::new(
            None,
            author.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("call-close-1"),
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::ok("HTTP/1.1 404 Not Found"),
                duration_ms: 5,
            },
        ))
        .await
        .unwrap();
    FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "GET /api/orders",
            "auth:unauth",
            FrontierUpdateKind::HardClosed,
            ev_close.as_str(),
            author.clone(),
        ),
        3,
    )
    .await
    .unwrap();

    let allowed = m07.on_stop(&pctx, &stop_ctx).await.unwrap();
    assert_eq!(
        allowed,
        HookDecision::Continue,
        "M07::on_stop must allow stop when only Inferred & IsolatedNoise remain"
    );

    // 5. FrontierPump (`pop_top_k`) still dispatches Inferred ahead of IsolatedNoise.
    let popped = FrontierMatrix::pop_top_k(bb.as_ref(), 1, &author).await.unwrap();
    assert_eq!(popped.len(), 1);
    assert_eq!(popped[0].surface_key, "GET /api/inferred_beta");

    // 6. Zero-entropy sibling damping damps dynamic sibling `/items/99999` (0.1x)
    //    while exempting fixed dictionary action leaf `/items/admin` (1.0x).
    for _ in 0..5 {
        observe_prefix_response(bb.as_ref(), "/items", "same-skeleton", false, 5, &author)
            .await
            .unwrap();
    }
    let (dyn_cell, _) = FrontierMatrix::upsert_cell(
        bb.as_ref(),
        "GET /items/99999",
        "access",
        1.0,
        false,
        &author,
    )
    .await
    .unwrap();
    let (fixed_cell, _) = FrontierMatrix::upsert_cell(
        bb.as_ref(),
        "GET /items/admin",
        "access",
        1.0,
        false,
        &author,
    )
    .await
    .unwrap();
    let pmap = load_prefix_damping_map(bb.as_ref()).await.unwrap();
    assert!(
        dyn_cell.effective_priority(&pmap) < 0.2,
        "dynamic sibling should be damped to ~0.1x: {}",
        dyn_cell.effective_priority(&pmap)
    );
    assert!(
        fixed_cell.effective_priority(&pmap) >= 1.0,
        "fixed action leaf /items/admin must be exempt from sibling damping: {}",
        fixed_cell.effective_priority(&pmap)
    );

    // 6. Lenient JSON-stringified `records` argument (common LLM quirk) succeeds cleanly.
    let stringified_call = ToolCallSpec::new(
        ToolCallId::from_string("call-upsert-str"),
        "frontier_upsert",
        json!({
            "records": r#"[{"uri": "GET /api/stringified", "dims": ["access"], "trust": "confirmed"}]"#
        }),
    );
    let str_out = m14
        .wrap_tool_call(
            &pctx,
            &tctx,
            stringified_call,
            ToolCallNext::new(|_call| Box::pin(async { Ok(ToolOutput::ok("noop")) })),
        )
        .await
        .expect("stringified records must parse cleanly");
    assert!(!str_out.is_error, "stringified records should succeed: {str_out:?}");
    let str_cell = FrontierMatrix::get_cell(bb.as_ref(), "GET /api/stringified", "access")
        .await
        .unwrap()
        .expect("stringified record must be stored in FrontierMatrix");
    assert_eq!(str_cell.trust, FrontierTrust::Confirmed);
}
