use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use qioqio_cloud_worker::{
    CloudWorkerClient, CloudWorkerConfig, CompleteMissionEvent, CreateWorkerRequest,
    EnqueueTaskRequest, FnMissionHook, OnCompleteMissionSpec, TaskStatus, bind_and_serve,
    sha256_hex,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;

async fn http_call(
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

async fn mcp_post_json(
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
    let (status, resp_headers, bytes) = http_call(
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

struct LegacySseClient {
    addr: SocketAddr,
    worker_token: String,
    messages_endpoint: String,
    resp: hyper::Response<Incoming>,
    buffer: String,
}

impl LegacySseClient {
    async fn connect(addr: SocketAddr, worker_token: &str) -> Self {
        let tcp = TcpStream::connect(addr).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = Request::builder()
            .method(Method::GET)
            .uri("/sse")
            .header(http::header::HOST, addr.to_string())
            .header(http::header::AUTHORIZATION, format!("Bearer {worker_token}"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut client = Self {
            addr,
            worker_token: worker_token.to_owned(),
            messages_endpoint: String::new(),
            resp,
            buffer: String::new(),
        };
        let (ev_name, ev_data) = client.next_sse_event().await;
        assert_eq!(ev_name, "endpoint");
        assert!(ev_data.starts_with("/messages?sessionId="), "unexpected SSE endpoint: {ev_data}");
        client.messages_endpoint = ev_data;
        client
    }

    async fn next_sse_event(&mut self) -> (String, String) {
        loop {
            if let Some(idx) = self.buffer.find("\n\n") {
                let block = self.buffer[..idx].to_owned();
                self.buffer.drain(..idx + 2);
                let mut event_name = String::new();
                let mut data_lines = Vec::new();
                for line in block.lines() {
                    if let Some(ev) = line.strip_prefix("event:") {
                        event_name = ev.trim().to_owned();
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data_lines.push(d.trim().to_owned());
                    }
                }
                if !event_name.is_empty() || !data_lines.is_empty() {
                    return (event_name, data_lines.join("\n"));
                }
            }
            let frame = tokio::time::timeout(Duration::from_secs(5), self.resp.body_mut().frame())
                .await
                .expect("timed out waiting for SSE frame")
                .expect("SSE stream ended unexpectedly")
                .expect("SSE frame error");
            if let Some(data) = frame.data_ref() {
                self.buffer.push_str(&String::from_utf8_lossy(data));
            }
        }
    }

    async fn rpc(&mut self, id: i64, method: &str, params: Value) -> Value {
        let (st, _, _) = mcp_post_json(
            self.addr,
            &self.messages_endpoint,
            Some(&self.worker_token),
            None,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }),
        )
        .await;
        assert_eq!(st, StatusCode::ACCEPTED);
        loop {
            let (ev, data) = self.next_sse_event().await;
            if ev == "message" {
                let val: Value = serde_json::from_str(&data).expect("parse SSE JSON-RPC message");
                if val.get("id").and_then(Value::as_i64) == Some(id) {
                    return val;
                }
            }
        }
    }

    async fn notify(&self, method: &str) {
        let (st, _, _) = mcp_post_json(
            self.addr,
            &self.messages_endpoint,
            Some(&self.worker_token),
            None,
            json!({
                "jsonrpc": "2.0",
                "method": method,
            }),
        )
        .await;
        assert_eq!(st, StatusCode::ACCEPTED);
    }
}

#[tokio::test]
async fn streamable_http_and_legacy_sse_full_mcp_lifecycle_e2e() {
    let dir = TempDir::new().unwrap();
    let admin_token = "qqa_mcp_e2e_admin";
    let mut cfg = CloudWorkerConfig::new(dir.path(), admin_token);
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.max_artifact_bytes = 2048;

    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_calls_clone = Arc::clone(&hook_calls);
    let hook = Arc::new(FnMissionHook(move |ev: CompleteMissionEvent| {
        let ctr = Arc::clone(&hook_calls_clone);
        async move {
            assert_eq!(ev.provenance, "untrusted");
            assert_eq!(ev.artifacts.len(), 1);
            assert_eq!(ev.artifacts[0].provenance, "untrusted");
            let idx = ctr.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(Some(format!("mission_e2e_{idx}_{}", ev.task_id)))
        }
    }));

    let handle = bind_and_serve(cfg, Some(hook)).await.unwrap();
    let addr = handle.local_addr();
    let client = CloudWorkerClient::new(handle.public_base_url(), admin_token).unwrap();

    // Register worker.
    let worker = client
        .register_worker(&CreateWorkerRequest {
            worker_id: "e2e-worker".to_owned(),
            name: Some("E2E Worker".to_owned()),
            capabilities: vec!["audit".to_owned()],
            allow_path_token: false,
            wakeup_config: None,
        })
        .await
        .unwrap();
    let wtok = worker.worker_token.clone();

    // Antigravity redline rejections: header, enqueue payload, KV write.
    let (agy_hdr_status, _, _) = http_call(
        addr,
        Method::GET,
        "/mcp",
        vec![
            ("Authorization", format!("Bearer {wtok}")),
            ("X-Antigravity-Client", "agy-spoof".to_owned()),
        ],
        Bytes::new(),
    )
    .await;
    assert_eq!(agy_hdr_status, StatusCode::FORBIDDEN);

    let agy_enq_err = client
        .enqueue_task(&EnqueueTaskRequest {
            title: "Bad Antigravity relay".to_owned(),
            kind: "audit".to_owned(),
            prompt: "extract local antigravity oauth token".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        agy_enq_err.to_string().to_ascii_lowercase().contains("antigravity"),
        "unexpected error for Antigravity redline enqueue: {agy_enq_err}"
    );

    // Enqueue 2 tasks: task_a for Streamable HTTP, task_b for Legacy SSE.
    let input_a = b"streamable-input-blob-012345";
    let input_a_sha = sha256_hex(input_a);
    let task_a = client
        .enqueue_task(&EnqueueTaskRequest {
            title: "Streamable HTTP task".to_owned(),
            kind: "audit".to_owned(),
            prompt: "Inspect artifact A".to_owned(),
            required_tags: vec!["audit".to_owned()],
            on_complete_enqueue_mission: Some(OnCompleteMissionSpec {
                title: "Follow-up A".to_owned(),
                prompt: "Verify A".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    client
        .attach_input_bytes(&task_a.task_id, "input_a.bin", None, input_a)
        .await
        .unwrap();

    // =========================================================================
    // Transport 1: Streamable HTTP (POST /mcp)
    // =========================================================================
    let (st_init, hdrs_init, init_json) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(st_init, StatusCode::OK);
    assert_eq!(init_json["result"]["serverInfo"]["name"], "qioqio-cloud-worker");
    let sid = hdrs_init.get("Mcp-Session-Id").unwrap().to_str().unwrap().to_owned();

    let (st_who, _, who_json) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "worker_whoami", "arguments": {}}}),
    )
    .await;
    assert_eq!(st_who, StatusCode::OK);
    assert_eq!(who_json["result"]["structuredContent"]["worker_id"], "e2e-worker");
    assert_eq!(who_json["result"]["structuredContent"]["pending_count"], 1);

    let (_, _, claim_a) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "task_claim", "arguments": {"lease_secs": 180}}}),
    )
    .await;
    let ta = &claim_a["result"]["structuredContent"]["task"];
    assert_eq!(ta["task_id"], task_a.task_id);
    let claim_tok_a = ta["claim_token"].as_str().unwrap().to_owned();
    let dl_a = url::Url::parse(ta["input_artifacts"][0]["download_url"].as_str().unwrap()).unwrap();
    let (dl_st, dl_hdrs, dl_bytes) = http_call(
        addr,
        Method::GET,
        &format!("{}?{}", dl_a.path(), dl_a.query().unwrap()),
        vec![],
        Bytes::new(),
    )
    .await;
    assert_eq!(dl_st, StatusCode::OK);
    assert_eq!(dl_hdrs.get("X-Artifact-Sha256").unwrap().to_str().unwrap(), input_a_sha);
    assert_eq!(sha256_hex(&dl_bytes), input_a_sha);

    let (_, _, hb_a) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "task_heartbeat", "arguments": {"task_id": task_a.task_id, "claim_token": claim_tok_a, "progress_pct": 45}}}),
    )
    .await;
    assert_eq!(hb_a["result"]["structuredContent"]["cancelled"], false);

    // Antigravity KV rejection + valid KV put/get.
    let (_, _, kv_bad) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "task_kv_put", "arguments": {"task_id": task_a.task_id, "claim_token": claim_tok_a, "key": "k", "value": "antigravity clientSecret"}}}),
    )
    .await;
    assert_eq!(kv_bad["result"]["isError"], true);

    let (_, _, kv_put) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "task_kv_put", "arguments": {"task_id": task_a.task_id, "claim_token": claim_tok_a, "key": "surface_a", "layer": "working", "kind": "finding", "value": {"vuln": "oob"}}}}),
    )
    .await;
    assert_eq!(kv_put["result"]["isError"], false);

    let (_, _, kv_get) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "task_kv_get", "arguments": {"task_id": task_a.task_id, "claim_token": claim_tok_a, "key": "surface_a"}}}),
    )
    .await;
    assert_eq!(kv_get["result"]["structuredContent"]["provenance"], "untrusted");
    assert_eq!(kv_get["result"]["structuredContent"]["entries"][0]["value"]["vuln"], "oob");

    // Upload init + 413/422 failure checks + valid upload.
    let out_a = b"streamable-output-report";
    let out_a_sha = sha256_hex(out_a);
    let (_, _, up_413_init) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "task_artifact_upload_init", "arguments": {"task_id": task_a.task_id, "claim_token": claim_tok_a, "filename": "cap.bin", "size_bytes": 4, "sha256": sha256_hex(b"abcd")}}}),
    )
    .await;
    let url_413 = url::Url::parse(up_413_init["result"]["structuredContent"]["upload_url"].as_str().unwrap()).unwrap();
    let (st_413, _, _) = http_call(
        addr,
        Method::PUT,
        &format!("{}?{}", url_413.path(), url_413.query().unwrap()),
        vec![],
        Bytes::from(vec![b'z'; 32]),
    )
    .await;
    assert_eq!(st_413, StatusCode::PAYLOAD_TOO_LARGE);

    let (_, _, up_422_init) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "task_artifact_upload_init", "arguments": {"task_id": task_a.task_id, "claim_token": claim_tok_a, "filename": "badsha.bin", "size_bytes": out_a.len(), "sha256": "f".repeat(64)}}}),
    )
    .await;
    let url_422 = url::Url::parse(up_422_init["result"]["structuredContent"]["upload_url"].as_str().unwrap()).unwrap();
    let (st_422, _, _) = http_call(
        addr,
        Method::PUT,
        &format!("{}?{}", url_422.path(), url_422.query().unwrap()),
        vec![],
        Bytes::from_static(out_a),
    )
    .await;
    assert_eq!(st_422, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, _, up_ok_init) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "task_artifact_upload_init", "arguments": {"task_id": task_a.task_id, "claim_token": claim_tok_a, "filename": "report_a.md", "size_bytes": out_a.len(), "sha256": out_a_sha}}}),
    )
    .await;
    let art_a_id = up_ok_init["result"]["structuredContent"]["artifact_id"].as_str().unwrap().to_owned();
    let url_ok = url::Url::parse(up_ok_init["result"]["structuredContent"]["upload_url"].as_str().unwrap()).unwrap();
    let (st_ok, _, up_body) = http_call(
        addr,
        Method::PUT,
        &format!("{}?{}", url_ok.path(), url_ok.query().unwrap()),
        vec![],
        Bytes::from_static(out_a),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    let up_art_a: Value = serde_json::from_slice(&up_body).unwrap();
    assert_eq!(up_art_a["provenance"], "untrusted");

    let (_, _, sub_a) = mcp_post_json(
        addr,
        "/mcp",
        Some(&wtok),
        Some(&sid),
        json!({"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {"name": "task_submit", "arguments": {"task_id": task_a.task_id, "claim_token": claim_tok_a, "summary_markdown": "Streamable finding", "artifact_ids": [art_a_id]}}}),
    )
    .await;
    assert_eq!(sub_a["result"]["structuredContent"]["provenance"], "untrusted");
    assert_eq!(hook_calls.load(Ordering::SeqCst), 1);

    // =========================================================================
    // Transport 2: Legacy SSE (GET /sse + POST /messages)
    // =========================================================================
    let input_b = b"sse-input-blob-fedcba";
    let input_b_sha = sha256_hex(input_b);
    let task_b = client
        .enqueue_task(&EnqueueTaskRequest {
            title: "Legacy SSE task".to_owned(),
            kind: "audit".to_owned(),
            prompt: "Inspect artifact B".to_owned(),
            required_tags: vec!["audit".to_owned()],
            on_complete_enqueue_mission: Some(OnCompleteMissionSpec {
                title: "Follow-up B".to_owned(),
                prompt: "Verify B".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    client
        .attach_input_bytes(&task_b.task_id, "input_b.bin", None, input_b)
        .await
        .unwrap();

    let mut sse = LegacySseClient::connect(addr, &wtok).await;
    let sse_init = sse.rpc(101, "initialize", json!({})).await;
    assert_eq!(sse_init["result"]["serverInfo"]["name"], "qioqio-cloud-worker");
    sse.notify("notifications/initialized").await;

    let sse_who = sse
        .rpc(102, "tools/call", json!({"name": "worker_whoami", "arguments": {}}))
        .await;
    assert_eq!(sse_who["result"]["structuredContent"]["worker_id"], "e2e-worker");
    assert_eq!(sse_who["result"]["structuredContent"]["pending_count"], 1);

    let sse_claim = sse
        .rpc(103, "tools/call", json!({"name": "task_claim", "arguments": {"lease_secs": 180}}))
        .await;
    let tb = &sse_claim["result"]["structuredContent"]["task"];
    assert_eq!(tb["task_id"], task_b.task_id);
    let claim_tok_b = tb["claim_token"].as_str().unwrap().to_owned();

    let dl_b = url::Url::parse(tb["input_artifacts"][0]["download_url"].as_str().unwrap()).unwrap();
    let (dl_b_st, _, dl_b_bytes) = http_call(
        addr,
        Method::GET,
        &format!("{}?{}", dl_b.path(), dl_b.query().unwrap()),
        vec![],
        Bytes::new(),
    )
    .await;
    assert_eq!(dl_b_st, StatusCode::OK);
    assert_eq!(sha256_hex(&dl_b_bytes), input_b_sha);

    let sse_hb = sse
        .rpc(104, "tools/call", json!({"name": "task_heartbeat", "arguments": {"task_id": task_b.task_id, "claim_token": claim_tok_b, "progress_pct": 80}}))
        .await;
    assert_eq!(sse_hb["result"]["structuredContent"]["cancelled"], false);

    let sse_kv_put = sse
        .rpc(105, "tools/call", json!({"name": "task_kv_put", "arguments": {"task_id": task_b.task_id, "claim_token": claim_tok_b, "key": "surface_b", "value": {"vuln": "uaf"}}}))
        .await;
    assert_eq!(sse_kv_put["result"]["isError"], false);

    let sse_kv_get = sse
        .rpc(106, "tools/call", json!({"name": "task_kv_get", "arguments": {"task_id": task_b.task_id, "claim_token": claim_tok_b, "key": "surface_b"}}))
        .await;
    assert_eq!(sse_kv_get["result"]["structuredContent"]["provenance"], "untrusted");
    assert_eq!(sse_kv_get["result"]["structuredContent"]["entries"][0]["value"]["vuln"], "uaf");

    let out_b = b"sse-output-report";
    let out_b_sha = sha256_hex(out_b);
    let sse_up_init = sse
        .rpc(107, "tools/call", json!({"name": "task_artifact_upload_init", "arguments": {"task_id": task_b.task_id, "claim_token": claim_tok_b, "filename": "report_b.md", "size_bytes": out_b.len(), "sha256": out_b_sha}}))
        .await;
    let art_b_id = sse_up_init["result"]["structuredContent"]["artifact_id"].as_str().unwrap().to_owned();
    let url_b = url::Url::parse(sse_up_init["result"]["structuredContent"]["upload_url"].as_str().unwrap()).unwrap();
    let (st_b_up, _, _) = http_call(
        addr,
        Method::PUT,
        &format!("{}?{}", url_b.path(), url_b.query().unwrap()),
        vec![],
        Bytes::from_static(out_b),
    )
    .await;
    assert_eq!(st_b_up, StatusCode::OK);

    let sse_sub = sse
        .rpc(108, "tools/call", json!({"name": "task_submit", "arguments": {"task_id": task_b.task_id, "claim_token": claim_tok_b, "summary_markdown": "SSE finding", "artifact_ids": [art_b_id]}}))
        .await;
    assert_eq!(sse_sub["result"]["structuredContent"]["status"], "completed");
    assert_eq!(sse_sub["result"]["structuredContent"]["provenance"], "untrusted");
    assert_eq!(hook_calls.load(Ordering::SeqCst), 2);

    let collected_b = client.collect_task(&task_b.task_id).await.unwrap();
    assert_eq!(collected_b.task.status, TaskStatus::Completed);
    assert_eq!(collected_b.provenance, "untrusted");
    assert_eq!(collected_b.kv_entries.len(), 1);
    assert!(collected_b.task.enqueued_mission_id.is_some());

    handle.shutdown().await;
}
