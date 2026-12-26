use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use qioqio_cloud_worker::{
    CloudWorkerClient, CloudWorkerConfig, CompleteMissionEvent, CreateWorkerRequest,
    EnqueueTaskRequest, FnMissionHook, OnCompleteMissionSpec, bind_and_serve, sha256_hex,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;

async fn raw_http(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    headers: Vec<(&str, String)>,
    body: Bytes,
) -> (StatusCode, http::HeaderMap, Bytes) {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut builder = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(http::header::HOST, addr.to_string());
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let req = builder.body(Full::new(body)).unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, resp_headers, bytes)
}

async fn mcp_post(
    addr: SocketAddr,
    path: &str,
    bearer: Option<&str>,
    session_id: Option<&str>,
    payload: Value,
) -> (StatusCode, http::HeaderMap, Value) {
    let mut headers = vec![("Content-Type", "application/json".to_owned())];
    if let Some(tok) = bearer {
        headers.push(("Authorization", format!("Bearer {tok}")));
    }
    if let Some(sid) = session_id {
        headers.push(("Mcp-Session-Id", sid.to_owned()));
    }
    let (status, resp_headers, bytes) = raw_http(
        addr,
        Method::POST,
        path,
        headers,
        Bytes::from(serde_json::to_vec(&payload).unwrap()),
    )
    .await;
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, resp_headers, json)
}

#[tokio::test]
async fn streamable_http_mcp_transfers_and_mission_hook_e2e() {
    let dir = TempDir::new().unwrap();
    let admin_token = "qqa_admin_secret_e2e";
    let mut cfg = CloudWorkerConfig::new(dir.path(), admin_token);
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.max_artifact_bytes = 4096;

    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_calls_clone = Arc::clone(&hook_calls);
    let hook = Arc::new(FnMissionHook(move |ev: CompleteMissionEvent| {
        let ctr = Arc::clone(&hook_calls_clone);
        async move {
            assert_eq!(ev.provenance, "untrusted");
            assert_eq!(ev.artifacts.len(), 1);
            assert_eq!(ev.artifacts[0].provenance, "untrusted");
            ctr.fetch_add(1, Ordering::SeqCst);
            Ok(Some(format!("mission_from_{}", ev.task_id)))
        }
    }));

    let handle = bind_and_serve(cfg, Some(hook)).await.unwrap();
    let addr = handle.local_addr();
    let client = CloudWorkerClient::new(handle.public_base_url(), admin_token).unwrap();

    // 1. /health leaks nothing except {"ok":true}.
    let (st, _, health_bytes) = raw_http(addr, Method::GET, "/health", vec![], Bytes::new()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health_bytes.as_ref(), b"{\"ok\":true}");
    assert!(client.health().await.unwrap());

    // 2. Register worker & verify worker_token cannot call /admin/v1/*.
    let created = client
        .register_worker(&CreateWorkerRequest {
            worker_id: "manus-1".to_owned(),
            name: Some("Manus".to_owned()),
            capabilities: vec!["cloud-vm".to_owned(), "browser".to_owned()],
            allow_path_token: false,
            wakeup_config: None,
        })
        .await
        .unwrap();
    let wtok = created.worker_token.clone();

    let (admin_deny, _, _) = raw_http(
        addr,
        Method::GET,
        "/admin/v1/workers",
        vec![("Authorization", format!("Bearer {wtok}"))],
        Bytes::new(),
    )
    .await;
    assert_eq!(admin_deny, StatusCode::UNAUTHORIZED);

    // Path-token mode is disabled for manus-1 -> must reject /w/{wtok}/mcp.
    let (path_deny, _, _) = mcp_post(
        addr,
        &format!("/w/{wtok}/mcp"),
        None,
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(path_deny, StatusCode::UNAUTHORIZED);

    // 3. Enqueue task + attach input artifact.
    let task = client
        .enqueue_task(&EnqueueTaskRequest {
            title: "Analyze bundle".to_owned(),
            kind: "audit".to_owned(),
            prompt: "Inspect input bundle".to_owned(),
            required_tags: vec!["cloud-vm".to_owned()],
            on_complete_enqueue_mission: Some(OnCompleteMissionSpec {
                title: "Verify cloud findings".to_owned(),
                prompt: "Follow up on untrusted findings".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();

    let input_bytes = b"0123456789abcdef-input-bundle";
    let input_sha = sha256_hex(input_bytes);
    client
        .attach_input_bytes(&task.task_id, "bundle.bin", Some("application/octet-stream"), input_bytes)
        .await
        .unwrap();

    // 4. Streamable HTTP MCP initialize -> tools/list -> worker_whoami -> task_claim.
    let (st_init, hdrs_init, init_json) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(st_init, StatusCode::OK);
    let sid = hdrs_init
        .get("Mcp-Session-Id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(init_json["result"]["serverInfo"]["name"], "qioqio-cloud-worker");

    // Notification -> 202 Accepted.
    let (st_notif, _, _) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    assert_eq!(st_notif, StatusCode::ACCEPTED);

    // tools/list -> exact 8 flat tools, zero FS/Git/Shell tools.
    let (st_list, _, list_json) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    let tool_names: Vec<&str> = list_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "worker_whoami",
            "task_claim",
            "task_heartbeat",
            "task_kv_get",
            "task_kv_put",
            "task_artifact_upload_init",
            "task_submit",
            "task_fail",
        ]
    );

    // worker_whoami
    let (_, _, who_json) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "worker_whoami", "arguments": {}}}),
    )
    .await;
    assert_eq!(who_json["result"]["structuredContent"]["worker_id"], "manus-1");
    assert_eq!(who_json["result"]["structuredContent"]["pending_count"], 1);

    // task_claim
    let (_, _, claim_json) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "task_claim", "arguments": {"lease_secs": 300}}}),
    )
    .await;
    let claimed_task = &claim_json["result"]["structuredContent"]["task"];
    assert_eq!(claimed_task["task_id"], task.task_id);
    let claim_token = claimed_task["claim_token"].as_str().unwrap().to_owned();
    let in_art = &claimed_task["input_artifacts"][0];
    assert_eq!(in_art["sha256"], input_sha);
    let dl_url = url::Url::parse(in_art["download_url"].as_str().unwrap()).unwrap();
    let dl_path_q = format!("{}?{}", dl_url.path(), dl_url.query().unwrap());

    // 5. Download input artifact: Range request + reusable full download.
    let (st_range, hdrs_range, range_bytes) = raw_http(
        addr,
        Method::GET,
        &dl_path_q,
        vec![("Range", "bytes=0-9".to_owned())],
        Bytes::new(),
    )
    .await;
    assert_eq!(st_range, StatusCode::PARTIAL_CONTENT);
    assert_eq!(range_bytes.as_ref(), b"0123456789");
    assert_eq!(hdrs_range.get("X-Artifact-Sha256").unwrap().to_str().unwrap(), input_sha);

    let (st_full, _, full_bytes) = raw_http(
        addr,
        Method::GET,
        dl_url.path(),
        vec![("Authorization", format!("Bearer {}", in_art["download_token"].as_str().unwrap()))],
        Bytes::new(),
    )
    .await;
    assert_eq!(st_full, StatusCode::OK);
    assert_eq!(full_bytes.as_ref(), input_bytes);

    // 6. Heartbeat & task_kv_put/get (plus Antigravity rejection).
    let (_, _, hb_json) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "task_heartbeat", "arguments": {"task_id": task.task_id, "claim_token": claim_token, "progress_pct": 50, "note": "halfway"}}}),
    )
    .await;
    assert_eq!(hb_json["result"]["structuredContent"]["cancelled"], false);

    let (_, _, kv_err) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "task_kv_put", "arguments": {"task_id": task.task_id, "claim_token": claim_token, "key": "bad", "value": "antigravity token"}}}),
    )
    .await;
    assert_eq!(kv_err["result"]["isError"], true);

    let (_, _, kv_ok) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "task_kv_put", "arguments": {"task_id": task.task_id, "claim_token": claim_token, "key": "finding_1", "value": {"msg": "checked"}}}}),
    )
    .await;
    assert_eq!(kv_ok["result"]["isError"], false);

    // 7. Upload ticket tests: oversized 413, tampered SHA-256 422, valid upload, single-use replay 409.
    let out_payload = b"verified-cloud-output-payload";
    let out_sha = sha256_hex(out_payload);

    // 7a. Oversized against max_artifact_bytes (4096) rejected at init or PUT 413.
    let (_, _, up_small_init) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "task_artifact_upload_init", "arguments": {"task_id": task.task_id, "claim_token": claim_token, "filename": "small.bin", "size_bytes": 10, "sha256": sha256_hex(b"0123456789")}}}),
    )
    .await;
    let small_url = url::Url::parse(up_small_init["result"]["structuredContent"]["upload_url"].as_str().unwrap()).unwrap();
    let (st_413, _, _) = raw_http(
        addr,
        Method::PUT,
        &format!("{}?{}", small_url.path(), small_url.query().unwrap()),
        vec![],
        Bytes::from(vec![b'x'; 64]),
    )
    .await;
    assert_eq!(st_413, StatusCode::PAYLOAD_TOO_LARGE);

    // 7b. Tampered SHA-256 -> 422 Unprocessable Entity.
    let (_, _, up_bad_sha) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "task_artifact_upload_init", "arguments": {"task_id": task.task_id, "claim_token": claim_token, "filename": "tampered.bin", "size_bytes": out_payload.len(), "sha256": "0".repeat(64)}}}),
    )
    .await;
    let bad_sha_url = url::Url::parse(up_bad_sha["result"]["structuredContent"]["upload_url"].as_str().unwrap()).unwrap();
    let (st_422, _, _) = raw_http(
        addr,
        Method::PUT,
        &format!("{}?{}", bad_sha_url.path(), bad_sha_url.query().unwrap()),
        vec![],
        Bytes::from_static(out_payload),
    )
    .await;
    assert_eq!(st_422, StatusCode::UNPROCESSABLE_ENTITY);

    // 7c. Valid upload -> 200 OK, and replay PUT -> 409 Conflict.
    let (_, _, up_good) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "task_artifact_upload_init", "arguments": {"task_id": task.task_id, "claim_token": claim_token, "filename": "output.txt", "size_bytes": out_payload.len(), "sha256": out_sha, "content_type": "text/plain"}}}),
    )
    .await;
    let up_sc = &up_good["result"]["structuredContent"];
    let output_artifact_id = up_sc["artifact_id"].as_str().unwrap().to_owned();
    let good_url = url::Url::parse(up_sc["upload_url"].as_str().unwrap()).unwrap();
    let good_path_q = format!("{}?{}", good_url.path(), good_url.query().unwrap());

    let (st_up, _, up_resp_bytes) = raw_http(
        addr,
        Method::PUT,
        &good_path_q,
        vec![],
        Bytes::from_static(out_payload),
    )
    .await;
    assert_eq!(st_up, StatusCode::OK);
    let up_art_json: Value = serde_json::from_slice(&up_resp_bytes).unwrap();
    assert_eq!(up_art_json["status"], "ready");
    assert_eq!(up_art_json["provenance"], "untrusted");

    let (st_replay, _, _) = raw_http(
        addr,
        Method::PUT,
        &good_path_q,
        vec![],
        Bytes::from_static(out_payload),
    )
    .await;
    assert_eq!(st_replay, StatusCode::CONFLICT);

    // 8. Submit task -> triggers hook once; duplicate submit is idempotent and does NOT re-trigger hook.
    let (_, _, sub1) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {"name": "task_submit", "arguments": {"task_id": task.task_id, "claim_token": claim_token, "summary_markdown": "Done!", "artifact_ids": [output_artifact_id]}}}),
    )
    .await;
    assert_eq!(sub1["result"]["structuredContent"]["status"], "completed");
    assert_eq!(sub1["result"]["structuredContent"]["provenance"], "untrusted");
    assert_eq!(sub1["result"]["structuredContent"]["already_completed"], false);
    assert_eq!(
        sub1["result"]["structuredContent"]["enqueued_mission_id"],
        format!("mission_from_{}", task.task_id)
    );
    assert_eq!(hook_calls.load(Ordering::SeqCst), 1);

    let (_, _, sub2) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 12, "method": "tools/call", "params": {"name": "task_submit", "arguments": {"task_id": task.task_id, "claim_token": claim_token, "summary_markdown": "Done!", "artifact_ids": [output_artifact_id]}}}),
    )
    .await;
    assert_eq!(sub2["result"]["structuredContent"]["already_completed"], true);
    assert_eq!(hook_calls.load(Ordering::SeqCst), 1);

    // 9. Admin collect + download_artifact_to_file.
    let collected = client.collect_task(&task.task_id).await.unwrap();
    assert_eq!(collected.provenance, "untrusted");
    assert_eq!(collected.summary_markdown, "Done!");
    assert_eq!(collected.kv_entries.len(), 1);
    let dl_dest = dir.path().join("collected_output.txt");
    let (dl_len, dl_sha) = client
        .download_artifact_to_file(&output_artifact_id, &dl_dest, Some(&out_sha))
        .await
        .unwrap();
    assert_eq!(dl_len, out_payload.len() as u64);
    assert_eq!(dl_sha, out_sha);
    assert_eq!(std::fs::read(&dl_dest).unwrap(), out_payload);

    // 10. DELETE /mcp terminates Streamable HTTP session.
    let (st_del, _, _) = raw_http(
        addr,
        Method::DELETE,
        "/mcp",
        vec![
            ("Authorization", format!("Bearer {wtok}")),
            ("Mcp-Session-Id", sid.clone()),
        ],
        Bytes::new(),
    )
    .await;
    assert_eq!(st_del, StatusCode::NO_CONTENT);

    let (st_after_del, _, _) = mcp_post(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 13, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(st_after_del, StatusCode::NOT_FOUND);

    handle.shutdown().await;
}

#[tokio::test]
async fn legacy_sse_and_path_token_handshake_e2e() {
    let dir = TempDir::new().unwrap();
    let admin_token = "qqa_sse_admin";
    let mut cfg = CloudWorkerConfig::new(dir.path(), admin_token);
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = bind_and_serve(cfg, None).await.unwrap();
    let addr = handle.local_addr();
    let client = CloudWorkerClient::new(handle.public_base_url(), admin_token).unwrap();

    let created = client
        .register_worker(&CreateWorkerRequest {
            worker_id: "sse-worker".to_owned(),
            name: None,
            capabilities: vec!["research".to_owned()],
            allow_path_token: true,
            wakeup_config: None,
        })
        .await
        .unwrap();
    let wtok = created.worker_token.clone();
    assert!(created.path_mcp_url.is_some());
    assert!(created.path_sse_url.is_some());

    // Open Legacy SSE via /w/{token}/sse.
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/w/{wtok}/sse"))
        .header(http::header::HOST, addr.to_string())
        .body(Full::new(Bytes::new()))
        .unwrap();
    let mut sse_resp = sender.send_request(req).await.unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    // Read first SSE event: event: endpoint.
    let frame1 = sse_resp.body_mut().frame().await.unwrap().unwrap();
    let endpoint_text = String::from_utf8(frame1.into_data().unwrap().to_vec()).unwrap();
    assert!(endpoint_text.contains("event: endpoint"));
    let data_line = endpoint_text
        .lines()
        .find_map(|l| l.strip_prefix("data: "))
        .unwrap()
        .trim()
        .to_owned();
    assert!(data_line.starts_with(&format!("/w/{wtok}/messages?sessionId=")));

    // POST JSON-RPC initialize to the emitted endpoint -> 202 Accepted, response arrives on SSE stream.
    let (st_msg, _, _) = mcp_post(
        addr,
        &data_line,
        None,
        None,
        json!({"jsonrpc": "2.0", "id": 99, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(st_msg, StatusCode::ACCEPTED);

    let frame2 = sse_resp.body_mut().frame().await.unwrap().unwrap();
    let msg_text = String::from_utf8(frame2.into_data().unwrap().to_vec()).unwrap();
    assert!(msg_text.contains("event: message"));
    assert!(msg_text.contains("\"id\":99"));
    assert!(msg_text.contains("qioqio-cloud-worker"));

    // Also verify standard Bearer /sse works.
    let tcp2 = TcpStream::connect(addr).await.unwrap();
    let (mut sender2, conn2) = hyper::client::conn::http1::handshake(TokioIo::new(tcp2))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn2.await;
    });
    let req2 = Request::builder()
        .method(Method::GET)
        .uri("/sse")
        .header(http::header::HOST, addr.to_string())
        .header(http::header::AUTHORIZATION, format!("Bearer {wtok}"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let mut sse_resp2 = sender2.send_request(req2).await.unwrap();
    assert_eq!(sse_resp2.status(), StatusCode::OK);
    let f2 = sse_resp2.body_mut().frame().await.unwrap().unwrap();
    let ep2 = String::from_utf8(f2.into_data().unwrap().to_vec()).unwrap();
    assert!(ep2.contains("data: /messages?sessionId="));

    handle.shutdown().await;
}
