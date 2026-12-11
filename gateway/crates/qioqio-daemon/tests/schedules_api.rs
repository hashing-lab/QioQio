mod support;

use serde_json::json;

#[tokio::test]
async fn control_api_schedules_crud_client_lease_and_mcp_tool() {
    let home = support::temp_home("schedules-api");
    let started = qioqio_gateway_daemon::start_runtime(support::test_options(&home))
        .await
        .expect("daemon start");
    let port = started.ports.control;
    let rt = started.runtime.clone();
    let token = rt.token.clone();
    let server_task = tokio::spawn(async move { started.run_until_shutdown().await });

    // Wait briefly until control server accepts
    let mut ready = false;
    for _ in 0..30 {
        let resp = support::http_request(port, "GET", "/api/health", None, None).await;
        if resp.status == 200 {
            ready = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(ready, "control API did not become ready");

    // 1. Create schedule
    let create_body = json!({
        "projectId": "proj-alpha",
        "threadId": "thr-alpha",
        "title": "Daily summary",
        "prompt": "Summarize today's git diff",
        "trigger": { "kind": "cron", "expr": "0 9 * * 1-5" },
        "workMode": "plan",
        "enabled": true,
        "tzOffsetSecs": 28800
    })
    .to_string();
    let resp = support::http_request(port, "POST", "/api/schedules", Some(&token), Some(&create_body)).await;
    assert_eq!(resp.status, 201, "create failed: {}", resp.body);
    let created = resp.json();
    let sched_id = created["schedule"]["id"].as_str().unwrap().to_owned();
    assert!(created["schedule"]["nextRunAtMs"].as_i64().is_some());

    // 2. List schedules filtered by projectId
    let list_resp = support::http_request(
        port,
        "GET",
        "/api/schedules?projectId=proj-alpha",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(list_resp.status, 200);
    assert_eq!(list_resp.json()["schedules"].as_array().unwrap().len(), 1);

    // 3. Patch (pause)
    let patch_body = json!({ "enabled": false, "title": "Daily summary (paused)" }).to_string();
    let patch_resp = support::http_request(
        port,
        "PATCH",
        &format!("/api/schedules/{sched_id}"),
        Some(&token),
        Some(&patch_body),
    )
    .await;
    assert_eq!(patch_resp.status, 200);
    assert_eq!(patch_resp.json()["schedule"]["enabled"], json!(false));

    // Claim in memory without dispatching any scheduled process.
    let (_, run) = rt.schedules.claim_manual_run(
        &sched_id, qioqio_gateway_daemon::schedules::now_unix_i64(), "desktop",
    ).expect("claim fixture run");

    // 4. Report run result
    let report_body = json!({
        "runId": run.id,
        "status": "succeeded",
        "executor": "desktop",
        "summary": "Verified 3 files"
    })
    .to_string();
    let report_resp = support::http_request(
        port,
        "POST",
        &format!("/api/schedules/{sched_id}/report"),
        Some(&token),
        Some(&report_body),
    )
    .await;
    assert_eq!(report_resp.status, 200);
    assert_eq!(report_resp.json()["schedule"]["lastStatus"], json!("succeeded"));

    // 5. Client lease heartbeat returns full schedules snapshot
    let lease_body = json!({
        "clientId": "desktop-test",
        "threadIds": ["thr-alpha"],
        "projectIds": ["proj-alpha"],
        "ttlMs": 15000
    })
    .to_string();
    let lease_resp = support::http_request(
        port,
        "POST",
        "/api/schedules/client-lease",
        Some(&token),
        Some(&lease_body),
    )
    .await;
    assert_eq!(lease_resp.status, 200);
    assert_eq!(lease_resp.json()["schedules"].as_array().unwrap().len(), 1);

    // 6. Execute qioqio.schedule.manage directly via ToolRuntime (same handler backing /api/mcp)
    rt.capabilities
        .set_policy_decision("tool", "tool-native-schedule-manage", "allow", 1_800_000_000_000)
        .expect("allow schedule manage tool");
    let tool_res = rt
        .tool_runtime
        .execute_tool(
            "qioqio.schedule.manage",
            json!({ "action": "list", "projectId": "proj-alpha" }),
            Some("sess-it"),
            None,
            None,
            None,
        )
        .await;
    assert!(tool_res.ok, "MCP schedule tool failed: {:?}", tool_res.error);
    assert_eq!(tool_res.output["schedules"].as_array().unwrap().len(), 1);

    // 6b. MCP `run_now` with active Desktop lease queues task for Desktop to pick up on next heartbeat
    let mcp_run = rt
        .tool_runtime
        .execute_tool(
            "qioqio.schedule.manage",
            json!({ "action": "run_now", "id": sched_id }),
            Some("sess-it"),
            None,
            None,
            None,
        )
        .await;
    assert!(mcp_run.ok, "MCP run_now failed: {:?}", mcp_run.error);
    assert_eq!(mcp_run.output["dispatchedBy"], json!("desktop"));

    let lease_claim = support::http_request(
        port,
        "POST",
        "/api/schedules/client-lease",
        Some(&token),
        Some(&lease_body),
    )
    .await;
    assert_eq!(lease_claim.status, 200);
    assert_eq!(
        lease_claim.json()["claimed"].as_array().unwrap().len(),
        1,
        "Desktop heartbeat must claim queued external manual run"
    );

    // 6c. Concurrent manual run while Running must return 409 Conflict
    let conflict_resp = support::http_request(
        port,
        "POST",
        &format!("/api/schedules/{sched_id}/run?source=desktop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(conflict_resp.status, 409);

    // 6d. Creating a past one-shot schedule must return 400 Bad Request
    let past_body = json!({
        "projectId": "proj-alpha",
        "title": "Past once",
        "prompt": "Should fail",
        "trigger": { "kind": "once", "runAtMs": 1_000_000 },
        "enabled": true
    })
    .to_string();
    let past_resp =
        support::http_request(port, "POST", "/api/schedules", Some(&token), Some(&past_body)).await;
    assert_eq!(past_resp.status, 400);

    // 7. Delete
    let del_resp = support::http_request(
        port,
        "DELETE",
        &format!("/api/schedules/{sched_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(del_resp.status, 200);
    assert_eq!(del_resp.json()["deleted"], json!(true));

    rt.request_shutdown();
    let _ = server_task.await;
    let _ = std::fs::remove_dir_all(&home);
}
