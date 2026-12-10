//! End-to-end verification of the full Schedule / Timer lifecycle across:
//! 1. Live `qioqiod` unified daemon (in-process `GatewayOnly` with ephemeral loopback ports & temp `QIOQIO_HOME`);
//! 2. Real `qioqio-harness` session where an Agent proactively invokes the native `schedule` tool
//!    to create, list, pause, resume, and delete persistent schedules;
//! 3. Real headless trigger execution: `qioqiod` spawns the real `qioqio-harness` binary,
//!    executes the scheduled prompt (writing a real artifact file on disk), records run history,
//!    and delivers a real HTTP JSON webhook callback;
//! 4. Real kernel-enforced `--work-mode plan` read-only execution on a scheduled task (blocking `write`
//!    and `schedule create`, while allowing `schedule list`);
//! 5. CLI `qioqio-harness schedule ...` subcommands and interactive `/schedule` slash commands.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use qioqio_cli::wiring::execute_schedule_slash_with_home;
use qioqiod::{SubsystemMode, UnifiedDaemonOptions, UnifiedDaemonRuntime};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qioqio-sched-e2e-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_json_file(dir: &Path, name: &str, body: Value) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, serde_json::to_string_pretty(&body).unwrap()).expect("write mock json");
    p
}

async fn http_json(
    port: u16,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&str>,
) -> (u16, Value) {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect control API");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n"
    );
    if let Some(b) = body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if let Some(b) = body {
        stream.write_all(b.as_bytes()).await.unwrap();
    }
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .expect("http timeout")
        .expect("read http");
    let text = String::from_utf8_lossy(&raw);
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
    let status: u16 = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let val = serde_json::from_str(resp_body.trim())
        .unwrap_or_else(|_| json!({ "raw": resp_body.trim() }));
    (status, val)
}

async fn start_live_daemon(home: &Path) -> (UnifiedDaemonRuntime, u16, String) {
    let mut opts = UnifiedDaemonOptions {
        mode: SubsystemMode::GatewayOnly,
        gateway: Default::default(),
        session_registry_path: None,
        remote_hub_bind: None,
    };
    opts.gateway.home_override = Some(home.to_path_buf());
    opts.gateway.ephemeral_ports = true;
    opts.gateway.test_keychain = true;
    let rt = UnifiedDaemonRuntime::start(opts)
        .await
        .expect("start live qioqiod");
    let port = rt.gateway_ports().expect("gateway ports").control;
    let token = std::fs::read_to_string(
        home.join("runtime")
            .join("router")
            .join("state")
            .join("control-api-token"),
    )
    .expect("read control api token")
    .trim()
    .to_owned();

    // Wait until /api/health responds 200
    for _ in 0..40 {
        let (st, _) = http_json(port, "GET", "/api/health", &token, None).await;
        if st == 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    (rt, port, token)
}

fn run_harness(
    home: &Path,
    base_url: Option<&str>,
    token: Option<&str>,
    args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    cmd.args(args)
        .env("QIOQIO_HOME", home)
        .env("HOME", home)
        .env_remove("QIOQIO_APP_SUPPORT");
    if let Some(url) = base_url {
        cmd.env("QIOQIO_GATEWAY_BASE_URL", url);
    } else {
        cmd.env_remove("QIOQIO_GATEWAY_BASE_URL");
    }
    if let Some(tok) = token {
        cmd.env("QIOQIO_GATEWAY_TOKEN", tok);
    } else {
        cmd.env_remove("QIOQIO_GATEWAY_TOKEN");
    }
    cmd.output().expect("spawn qioqio-harness")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_proactively_creates_triggers_pauses_resumes_and_deletes_schedule_live() {
    let home = temp_dir("agent-home");
    let workdir = temp_dir("agent-ws");
    let (rt, port, token) = start_live_daemon(&home).await;
    let base_url = format!("http://127.0.0.1:{port}");

    // 0. Spin up local webhook receiver to prove real completion callback delivery
    let hook_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_addr = hook_listener.local_addr().unwrap();
    let webhook_url = format!("http://{hook_addr}/schedule-done");
    let hook_task = tokio::spawn(async move {
        let (mut sock, _) = hook_listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let n = sock.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
        req
    });

    // 1. PHASE A: Real Agent turn proactively calls `schedule` tool to CREATE a recurring schedule
    let create_script = write_json_file(
        &workdir,
        "agent_create_schedule.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "sched-create-1",
                                "name": "schedule",
                                "arguments": {
                                    "action": "create",
                                    "title": "Repo health patrol",
                                    "prompt": "Write proof marker and report repository health",
                                    "trigger_kind": "interval",
                                    "every_secs": 60,
                                    "work_mode": "act",
                                    "max_runs": 3,
                                    "webhook_url": webhook_url
                                }
                            }
                        ],
                        "usage": {"input_tokens": 80, "output_tokens": 30, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Created recurring schedule 'Repo health patrol' every 60s.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 120, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let out = run_harness(
        &home,
        Some(&base_url),
        Some(&token),
        &[
            "chat",
            "--print",
            "--output-format",
            "stream-json",
            "--profile",
            "minimal",
            "--workdir",
            workdir.to_str().unwrap(),
            "--mock-script",
            create_script.to_str().unwrap(),
            "--prompt",
            "Create a 1-minute recurring health check schedule for this repo.",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "agent create turn failed: stdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stdout.contains("\"type\":\"schedule_update\""),
        "stream-json must emit schedule_update event on agent schedule tool call: {stdout}"
    );

    // Verify live qioqiod persisted the Agent-created schedule
    let (st, list_val) = http_json(port, "GET", "/api/schedules", &token, None).await;
    assert_eq!(st, 200);
    let schedules = list_val["schedules"].as_array().expect("schedules array");
    assert_eq!(schedules.len(), 1, "daemon must have 1 schedule created by agent");
    let sched_id = schedules[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(schedules[0]["title"], json!("Repo health patrol"));
    assert_eq!(schedules[0]["enabled"], json!(true));
    assert_eq!(schedules[0]["maxRuns"], json!(3));
    assert!(
        home.join("config").join("schedules.json").is_file(),
        "schedules.json must be atomically persisted on disk"
    );

    // 2. PHASE B: REAL Trigger! `qioqiod` spawns real `qioqio-harness` binary which writes a file on disk
    let trigger_script = write_json_file(
        &workdir,
        "scheduled_run_exec.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "write-proof-1",
                                "name": "write",
                                "arguments": {
                                    "path": "scheduled_trigger_proof.txt",
                                    "content": "triggered-by-qioqiod-schedule-ok\n"
                                }
                            }
                        ],
                        "usage": {"input_tokens": 70, "output_tokens": 25, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Scheduled patrol succeeded and wrote proof marker.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 90, "output_tokens": 18, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    // Point this daemon instance's headless runner at our compiled qioqio-harness binary & mock script
    // (100% isolated per-daemon, zero unsafe env mutation).
    let gw_rt = rt.gateway_runtime().expect("gateway runtime");
    gw_rt.schedules.set_headless_overrides(
        Some(PathBuf::from(env!("CARGO_BIN_EXE_qioqio-harness"))),
        Some(trigger_script),
    );

    let (run_st, run_val) = http_json(
        port,
        "POST",
        &format!("/api/schedules/{sched_id}/run"),
        &token,
        None,
    )
    .await;
    assert_eq!(run_st, 202, "manual run trigger failed: {run_val}");
    assert_eq!(run_val["dispatchedBy"], json!("qioqiod"));

    // Poll until real headless qioqio-harness finishes and reports Succeeded back to qioqiod
    let mut final_sched = Value::Null;
    let mut final_runs = Vec::new();
    for _ in 0..120 {
        let (gst, gval) = http_json(port, "GET", &format!("/api/schedules/{sched_id}"), &token, None).await;
        assert_eq!(gst, 200);
        if gval["schedule"]["lastStatus"] == json!("succeeded")
            || gval["schedule"]["lastStatus"] == json!("failed")
        {
            final_sched = gval["schedule"].clone();
            final_runs = gval["recentRuns"].as_array().cloned().unwrap_or_default();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert_eq!(
        final_sched["lastStatus"],
        json!("succeeded"),
        "real headless schedule run must succeed: sched={final_sched}, runs={final_runs:?}"
    );
    assert_eq!(final_sched["runCount"], json!(1));
    assert!(!final_runs.is_empty());
    assert_eq!(final_runs[0]["executor"], json!("qioqiod"));
    assert!(
        final_runs[0]["summary"]
            .as_str()
            .unwrap_or("")
            .contains("Scheduled patrol succeeded"),
        "run summary must capture agent output: {:?}",
        final_runs[0]
    );
    assert!(final_runs[0]["finishedAtMs"].as_i64().is_some());

    // Prove the real scheduled agent actually wrote the marker file into workdir!
    let marker = std::fs::read_to_string(workdir.join("scheduled_trigger_proof.txt"))
        .expect("scheduled agent must write scheduled_trigger_proof.txt to workspace");
    assert_eq!(marker, "triggered-by-qioqiod-schedule-ok\n");

    // Prove the real HTTP webhook fired with schedule.completed payload!
    let hook_req = tokio::time::timeout(Duration::from_secs(5), hook_task)
        .await
        .expect("webhook timed out")
        .expect("webhook join");
    assert!(hook_req.starts_with("POST /schedule-done HTTP/1.1"));
    assert!(hook_req.contains("schedule.completed"));
    assert!(hook_req.contains(&sched_id));

    // 3. PHASE C: Agent proactively PAUSES the schedule in a new session turn
    let pause_script = write_json_file(
        &workdir,
        "agent_pause_schedule.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "sched-pause-1",
                                "name": "schedule",
                                "arguments": {
                                    "action": "pause",
                                    "id": sched_id
                                }
                            }
                        ],
                        "usage": {"input_tokens": 60, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Paused the schedule as requested.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 80, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let pause_out = run_harness(
        &home,
        Some(&base_url),
        Some(&token),
        &[
            "chat",
            "--print",
            "--output-format",
            "stream-json",
            "--profile",
            "minimal",
            "--workdir",
            workdir.to_str().unwrap(),
            "--mock-script",
            pause_script.to_str().unwrap(),
            "--prompt",
            "Pause the repo health patrol schedule.",
        ],
    );
    assert!(
        pause_out.status.success(),
        "agent pause turn failed: {}",
        String::from_utf8_lossy(&pause_out.stderr)
    );

    let (pst, pval) = http_json(port, "GET", &format!("/api/schedules/{sched_id}"), &token, None).await;
    assert_eq!(pst, 200);
    assert_eq!(pval["schedule"]["enabled"], json!(false), "schedule must be paused");
    assert!(
        pval["schedule"]["nextRunAtMs"].is_null(),
        "paused schedule must have no nextRunAtMs"
    );
    // Verify paused schedule NEVER gets claimed by daemon even far in the future
    assert!(
        gw_rt
            .schedules
            .claim_due_for_daemon(i64::MAX / 2)
            .is_empty(),
        "paused schedule must never be claimed for execution"
    );

    // 4. PHASE D: CLI `qioqio-harness schedule resume / history / delete` against live qioqiod
    let resume_cli = run_harness(
        &home,
        Some(&base_url),
        Some(&token),
        &["schedule", "--json", "resume", &sched_id],
    );
    assert!(resume_cli.status.success());
    let resume_json: Value = serde_json::from_slice(&resume_cli.stdout).unwrap();
    assert_eq!(resume_json["transport"], json!("qioqiod"));
    assert_eq!(resume_json["result"]["schedule"]["enabled"], json!(true));
    assert!(resume_json["result"]["schedule"]["nextRunAtMs"].as_i64().is_some());

    let hist_cli = run_harness(
        &home,
        Some(&base_url),
        Some(&token),
        &["schedule", "--json", "history", &sched_id],
    );
    assert!(hist_cli.status.success());
    let hist_json: Value = serde_json::from_slice(&hist_cli.stdout).unwrap();
    assert!(
        !hist_json["result"]["recentRuns"]
            .as_array()
            .unwrap()
            .is_empty(),
        "CLI history must expose recorded run"
    );

    let del_cli = run_harness(
        &home,
        Some(&base_url),
        Some(&token),
        &["schedule", "--json", "delete", &sched_id],
    );
    assert!(del_cli.status.success());
    let (_, after_del) = http_json(port, "GET", "/api/schedules", &token, None).await;
    assert!(after_del["schedules"].as_array().unwrap().is_empty());

    // 5. PHASE E: REAL automatic timer expiration trigger (Once due in +1s -> wait -> tick_due_schedules_once)
    let auto_script = write_json_file(
        &workdir,
        "auto_due_exec.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "write-auto-1",
                                "name": "write",
                                "arguments": {
                                    "path": "auto_due_trigger_proof.txt",
                                    "content": "auto-timer-fired-ok\n"
                                }
                            }
                        ],
                        "usage": {"input_tokens": 60, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Auto-due timer executed cleanly.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 80, "output_tokens": 12, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );
    gw_rt.schedules.set_headless_overrides(
        Some(PathBuf::from(env!("CARGO_BIN_EXE_qioqio-harness"))),
        Some(auto_script),
    );
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let once_body = json!({
        "projectId": "proj-auto",
        "projectRoot": workdir.display().to_string(),
        "title": "Auto 1s timer",
        "prompt": "Write auto due proof file",
        "trigger": { "kind": "once", "runAtMs": now_ms + 800 },
        "workMode": "act",
        "enabled": true
    })
    .to_string();
    let (ost, oval) = http_json(port, "POST", "/api/schedules", &token, Some(&once_body)).await;
    assert_eq!(ost, 201, "create auto-due once schedule failed: {oval}");
    let once_id = oval["schedule"]["id"].as_str().unwrap().to_owned();

    // Wait until the 800ms timer actually expires, then run the daemon's real scheduler tick
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let fired = qioqiod::tick_due_schedules_once(gw_rt);
    assert_eq!(fired, 1, "daemon scheduler tick must automatically fire the due Once timer");

    let mut auto_done = false;
    for _ in 0..120 {
        let (_, gval) = http_json(port, "GET", &format!("/api/schedules/{once_id}"), &token, None).await;
        if gval["schedule"]["lastStatus"] == json!("succeeded")
            || gval["schedule"]["lastStatus"] == json!("failed")
        {
            assert_eq!(gval["schedule"]["lastStatus"], json!("succeeded"));
            assert_eq!(gval["schedule"]["enabled"], json!(false), "Once schedule must auto-disable after firing");
            auto_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(auto_done, "auto-due timer run did not complete in time");
    let auto_marker = std::fs::read_to_string(workdir.join("auto_due_trigger_proof.txt"))
        .expect("auto-due timer must execute real harness and create proof file");
    assert_eq!(auto_marker, "auto-timer-fired-ok\n");

    let _ = rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&workdir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headless_plan_mode_schedule_enforces_readonly_kernel_boundary() {
    let home = temp_dir("plan-home");
    let workdir = temp_dir("plan-ws");
    let (rt, port, token) = start_live_daemon(&home).await;

    // Create a Plan-mode schedule
    let create_body = json!({
        "projectId": "proj-plan",
        "projectRoot": workdir.display().to_string(),
        "title": "Read-only audit",
        "prompt": "Audit repo without writing",
        "trigger": { "kind": "cron", "expr": "@daily" },
        "workMode": "plan",
        "enabled": true
    })
    .to_string();
    let (cst, cval) = http_json(port, "POST", "/api/schedules", &token, Some(&create_body)).await;
    assert_eq!(cst, 201, "create plan schedule failed: {cval}");
    let sched_id = cval["schedule"]["id"].as_str().unwrap().to_owned();

    // Scripted agent attempts forbidden `write` AND forbidden `schedule create`, plus allowed `schedule list`
    let plan_script = write_json_file(
        &workdir,
        "plan_mode_attempt.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "forbidden-write",
                                "name": "write",
                                "arguments": {
                                    "path": "must_not_exist.txt",
                                    "content": "illegal write in plan mode"
                                }
                            },
                            {
                                "call_id": "forbidden-sched-create",
                                "name": "schedule",
                                "arguments": {
                                    "action": "create",
                                    "title": "Illegal",
                                    "prompt": "Should be blocked",
                                    "trigger_kind": "interval",
                                    "every_secs": 60
                                }
                            },
                            {
                                "call_id": "allowed-sched-list",
                                "name": "schedule",
                                "arguments": {
                                    "action": "list"
                                }
                            }
                        ],
                        "usage": {"input_tokens": 70, "output_tokens": 35, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Plan audit finished cleanly (writes blocked).",
                        "tool_calls": [],
                        "usage": {"input_tokens": 110, "output_tokens": 16, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let gw_rt = rt.gateway_runtime().expect("gateway runtime");
    gw_rt.schedules.set_headless_overrides(
        Some(PathBuf::from(env!("CARGO_BIN_EXE_qioqio-harness"))),
        Some(plan_script),
    );

    let (rst, _) = http_json(port, "POST", &format!("/api/schedules/{sched_id}/run"), &token, None).await;
    assert_eq!(rst, 202);

    let mut done = false;
    for _ in 0..120 {
        let (_, gval) = http_json(port, "GET", &format!("/api/schedules/{sched_id}"), &token, None).await;
        if gval["schedule"]["lastStatus"] == json!("succeeded")
            || gval["schedule"]["lastStatus"] == json!("failed")
        {
            done = true;
            assert_eq!(gval["schedule"]["lastStatus"], json!("succeeded"));
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert!(done, "plan mode scheduled run did not finish in time");
    assert!(
        !workdir.join("must_not_exist.txt").exists(),
        "--work-mode plan MUST block file writes at kernel PlanModePlugin boundary"
    );
    let (_, list_after) = http_json(port, "GET", "/api/schedules", &token, None).await;
    assert_eq!(
        list_after["schedules"].as_array().unwrap().len(),
        1,
        "--work-mode plan MUST block nested schedule create mutations"
    );

    let _ = rt.shutdown().await;
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&workdir);
}

#[tokio::test]
async fn cli_schedule_subcommand_and_slash_command_offline_crud() {
    let home = temp_dir("cli-offline-home");
    let workdir = temp_dir("cli-offline-ws");

    // 1. CLI `schedule add` with Cron macro `@daily` + `--max-runs` + `--max-retries`
    let add_out = run_harness(
        &home,
        None,
        None,
        &[
            "schedule",
            "--workdir",
            workdir.to_str().unwrap(),
            "--json",
            "add",
            "--title",
            "Morning digest",
            "--prompt",
            "Summarize repo changes",
            "--cron",
            "@daily",
            "--work-mode",
            "plan",
            "--max-runs",
            "5",
            "--max-retries",
            "2",
        ],
    );
    assert!(
        add_out.status.success(),
        "cli schedule add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let add_val: Value = serde_json::from_slice(&add_out.stdout).unwrap();
    assert_eq!(add_val["transport"], json!("local_file"));
    let id = add_val["result"]["schedule"]["id"].as_str().unwrap().to_owned();
    assert_eq!(add_val["result"]["schedule"]["maxRuns"], json!(5));
    assert_eq!(add_val["result"]["schedule"]["maxRetries"], json!(2));
    assert_eq!(add_val["result"]["schedule"]["workMode"], json!("plan"));

    // 2. Interactive `/schedule` slash command against the same isolated QIOQIO_HOME
    let slash_list = execute_schedule_slash_with_home(&workdir, Some(&home), true, None)
        .await
        .expect("/schedule list");
    assert!(slash_list.contains("Morning digest"));

    let slash_add = execute_schedule_slash_with_home(
        &workdir,
        Some(&home),
        true,
        Some("add cron @hourly Check build"),
    )
    .await
    .expect("/schedule add cron @hourly");
    assert!(slash_add.contains("Check build"));

    let slash_pause = execute_schedule_slash_with_home(
        &workdir,
        Some(&home),
        true,
        Some(&format!("pause {id}")),
    )
    .await
    .expect("/schedule pause");
    assert!(slash_pause.contains("paused"));

    let slash_rm = execute_schedule_slash_with_home(
        &workdir,
        Some(&home),
        true,
        Some(&format!("rm {id}")),
    )
    .await
    .expect("/schedule rm");
    assert!(slash_rm.contains("Deleted schedule"));

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&workdir);
}
