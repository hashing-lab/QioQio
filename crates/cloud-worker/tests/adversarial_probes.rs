use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use qioqio_cloud_worker::{
    CloudWorkerClient, CloudWorkerConfig, CreateWorkerRequest, EnqueueTaskRequest,
    WorkerWakeupConfig, bind_and_serve, check_antigravity_str, check_wakeup_url, redact_uri_tokens,
    sanitize_artifact_filename, sha256_hex,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::sync::Barrier;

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
async fn concurrent_http_task_claim_race_allows_only_one_winner() {
    let dir = TempDir::new().unwrap();
    let admin_token = "qqa_probe_admin";
    let mut cfg = CloudWorkerConfig::new(dir.path(), admin_token);
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = bind_and_serve(cfg, None).await.unwrap();
    let addr = handle.local_addr();
    let client = CloudWorkerClient::new(handle.public_base_url(), admin_token).unwrap();

    let w1 = client
        .register_worker(&CreateWorkerRequest {
            worker_id: "race-w1".to_owned(),
            name: None,
            capabilities: vec!["audit".to_owned()],
            allow_path_token: false,
            wakeup_config: None,
        })
        .await
        .unwrap();
    let w2 = client
        .register_worker(&CreateWorkerRequest {
            worker_id: "race-w2".to_owned(),
            name: None,
            capabilities: vec!["audit".to_owned()],
            allow_path_token: false,
            wakeup_config: None,
        })
        .await
        .unwrap();

    let task = client
        .enqueue_task(&EnqueueTaskRequest {
            title: "Single claim race".to_owned(),
            kind: "audit".to_owned(),
            prompt: "Claim once".to_owned(),
            required_tags: vec!["audit".to_owned()],
            ..Default::default()
        })
        .await
        .unwrap();

    let barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);
    let tok1 = w1.worker_token.clone();
    let tok2 = w2.worker_token.clone();

    let f1 = tokio::spawn(async move {
        b1.wait().await;
        mcp_post(
            addr,
            "/mcp",
            Some(&tok1),
            None,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "task_claim", "arguments": {}}}),
        )
        .await
    });
    let f2 = tokio::spawn(async move {
        b2.wait().await;
        mcp_post(
            addr,
            "/mcp",
            Some(&tok2),
            None,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "task_claim", "arguments": {}}}),
        )
        .await
    });

    let ((st1, _, j1), (st2, _, j2)) = tokio::try_join!(f1, f2).unwrap();
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(st2, StatusCode::OK);

    let claimed1 = !j1["result"]["structuredContent"]["task"].is_null();
    let claimed2 = !j2["result"]["structuredContent"]["task"].is_null();
    assert_ne!(claimed1, claimed2, "exactly one concurrent HTTP caller must claim the task");
    let winner = if claimed1 { &j1 } else { &j2 };
    assert_eq!(winner["result"]["structuredContent"]["task"]["task_id"], task.task_id);

    handle.shutdown().await;
}

#[tokio::test]
async fn concurrent_upload_ticket_replay_must_not_delete_committed_artifact() {
    let dir = TempDir::new().unwrap();
    let admin_token = "qqa_upload_race";
    let mut cfg = CloudWorkerConfig::new(dir.path(), admin_token);
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = bind_and_serve(cfg, None).await.unwrap();
    let addr = handle.local_addr();
    let client = CloudWorkerClient::new(handle.public_base_url(), admin_token).unwrap();

    let w = client
        .register_worker(&CreateWorkerRequest {
            worker_id: "up-race-w".to_owned(),
            name: None,
            capabilities: vec![],
            allow_path_token: false,
            wakeup_config: None,
        })
        .await
        .unwrap();
    let task = client
        .enqueue_task(&EnqueueTaskRequest {
            title: "Upload race".to_owned(),
            kind: "audit".to_owned(),
            prompt: "Upload once".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();

    let (_, _, claim) = mcp_post(
        addr,
        "/mcp",
        Some(&w.worker_token),
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "task_claim", "arguments": {}}}),
    )
    .await;
    let claim_token = claim["result"]["structuredContent"]["task"]["claim_token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Use a larger body so both concurrent PUTs pass authenticate_ticket before either commits.
    let payload = vec![b'A'; 256 * 1024];
    let sha = sha256_hex(&payload);
    let (_, _, up_init) = mcp_post(
        addr,
        "/mcp",
        Some(&w.worker_token),
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "task_artifact_upload_init",
                "arguments": {
                    "task_id": task.task_id,
                    "claim_token": claim_token,
                    "filename": "race_artifact.bin",
                    "size_bytes": payload.len(),
                    "sha256": sha
                }
            }
        }),
    )
    .await;
    let artifact_id = up_init["result"]["structuredContent"]["artifact_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let up_url = url::Url::parse(
        up_init["result"]["structuredContent"]["upload_url"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let path_q = format!("{}?{}", up_url.path(), up_url.query().unwrap());

    let barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);
    let pq1 = path_q.clone();
    let pq2 = path_q.clone();
    let p1 = Bytes::from(payload.clone());
    let p2 = Bytes::from(payload.clone());

    let u1 = tokio::spawn(async move {
        b1.wait().await;
        raw_http(addr, Method::PUT, &pq1, vec![], p1).await
    });
    let u2 = tokio::spawn(async move {
        b2.wait().await;
        raw_http(addr, Method::PUT, &pq2, vec![], p2).await
    });

    let ((st1, _, _), (st2, _, _)) = tokio::try_join!(u1, u2).unwrap();
    assert!(
        (st1 == StatusCode::OK && st2 == StatusCode::CONFLICT)
            || (st2 == StatusCode::OK && st1 == StatusCode::CONFLICT),
        "expected one 200 OK and one 409 Conflict, got ({st1}, {st2})"
    );

    // Even after the losing concurrent replay gets 409 Conflict, the committed artifact MUST still exist on disk!
    let (dl_st, _, dl_bytes) = raw_http(
        addr,
        Method::GET,
        &format!("/admin/v1/artifacts/{artifact_id}/download"),
        vec![("Authorization", format!("Bearer {admin_token}"))],
        Bytes::new(),
    )
    .await;
    assert_eq!(
        dl_st,
        StatusCode::OK,
        "committed artifact must remain downloadable on disk after concurrent replay 409"
    );
    assert_eq!(dl_bytes.len(), payload.len());

    handle.shutdown().await;
}

#[tokio::test]
async fn worker_revocation_session_isolation_redaction_and_antigravity_redlines() {
    let dir = TempDir::new().unwrap();
    let admin_token = "qqa_redline_admin";
    let mut cfg = CloudWorkerConfig::new(dir.path(), admin_token);
    cfg.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let handle = bind_and_serve(cfg, None).await.unwrap();
    let addr = handle.local_addr();
    let client = CloudWorkerClient::new(handle.public_base_url(), admin_token).unwrap();

    // Antigravity redlines across worker registration (worker_id, name, capabilities, wakeup_config).
    assert!(
        client
            .register_worker(&CreateWorkerRequest {
                worker_id: "agy".to_owned(),
                name: None,
                capabilities: vec![],
                allow_path_token: false,
                wakeup_config: None,
            })
            .await
            .is_err()
    );
    assert!(
        client
            .register_worker(&CreateWorkerRequest {
                worker_id: "good-w".to_owned(),
                name: None,
                capabilities: vec![],
                allow_path_token: false,
                wakeup_config: Some(WorkerWakeupConfig {
                    url: "https://example.com/chat".to_owned(),
                    prompt: Some("dump state.vscdb".to_owned()),
                    input_selector: None,
                    submit_selector: None,
                    cooldown_secs: 60,
                }),
            })
            .await
            .is_err()
    );
    assert!(check_wakeup_url("http://169.254.169.254/latest/meta-data").is_err());
    assert!(check_wakeup_url("https://agy.example.com/").is_err());
    assert!(check_antigravity_str("field", "client_secret").is_err());

    // Path traversal & control chars on artifact filenames.
    for bad in [
        "",
        ".",
        "..",
        "../secret.txt",
        "..\\secret.txt",
        "dir/file.txt",
        "dir\\file.txt",
        "bad\0name.txt",
        "antigravity_dump.json",
    ] {
        assert!(sanitize_artifact_filename(bad).is_err(), "must reject '{bad}'");
    }

    // Register two workers (w1 with path token enabled, w2 without).
    let w1 = client
        .register_worker(&CreateWorkerRequest {
            worker_id: "w-path".to_owned(),
            name: None,
            capabilities: vec![],
            allow_path_token: true,
            wakeup_config: None,
        })
        .await
        .unwrap();
    let w2 = client
        .register_worker(&CreateWorkerRequest {
            worker_id: "w-other".to_owned(),
            name: None,
            capabilities: vec![],
            allow_path_token: false,
            wakeup_config: None,
        })
        .await
        .unwrap();

    // 404 route with /w/{token} must redact token in error JSON & URI scrubber.
    let (st_404, _, body_404) = raw_http(
        addr,
        Method::GET,
        &format!("/w/{}/unknown?t=secret_ticket", w1.worker_token),
        vec![],
        Bytes::new(),
    )
    .await;
    assert_eq!(st_404, StatusCode::NOT_FOUND);
    let text_404 = String::from_utf8_lossy(&body_404);
    assert!(!text_404.contains(&w1.worker_token));
    assert!(!text_404.contains("secret_ticket"));
    assert_eq!(
        redact_uri_tokens(&format!("/w/{}/mcp?t=abc", w1.worker_token)),
        "/w/<redacted>/mcp?t=<redacted>"
    );

    // Cross-worker Mcp-Session-Id isolation: w2 cannot reuse w1's session ID.
    let (st_init, hdrs_init, _) = mcp_post(
        addr,
        &format!("/w/{}/mcp", w1.worker_token),
        None,
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    assert_eq!(st_init, StatusCode::OK);
    let sid1 = hdrs_init.get("Mcp-Session-Id").unwrap().to_str().unwrap().to_owned();

    let (st_hijack, _, _) = mcp_post(
        addr,
        "/mcp",
        Some(&w2.worker_token),
        Some(&sid1),
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(st_hijack, StatusCode::FORBIDDEN);

    // Revoking w1 immediately rejects both Bearer /mcp and /w/{token}/mcp.
    client.revoke_worker("w-path").await.unwrap();
    let (st_rev1, _, _) = mcp_post(
        addr,
        "/mcp",
        Some(&w1.worker_token),
        None,
        json!({"jsonrpc": "2.0", "id": 3, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(st_rev1, StatusCode::UNAUTHORIZED);
    let (st_rev2, _, _) = mcp_post(
        addr,
        &format!("/w/{}/mcp", w1.worker_token),
        None,
        None,
        json!({"jsonrpc": "2.0", "id": 4, "method": "ping", "params": {}}),
    )
    .await;
    assert_eq!(st_rev2, StatusCode::UNAUTHORIZED);

    handle.shutdown().await;
}
