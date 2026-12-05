//! CLI 端到端测试：真实 spawn `qioqio-cli` 二进制，对端是本测试内监听
//! 127.0.0.1 临时端口的 fake Control API（回放契约形状响应）。验证：
//! JSON 输出、退出码（0/2/3）、错误信封透传、token 携带、`ca init`
//! 本地路径（0600）。不触碰真实系统。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

/// fake Control API：按固定剧本响应，并记录收到的请求。
struct FakeControl {
    port: u16,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl FakeControl {
    fn start(script: Vec<(u16, String)>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_for_thread = std::sync::Arc::clone(&seen);
        thread::spawn(move || {
            let mut responses = script.into_iter();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let Some((status, body)) = responses.next() else {
                    break;
                };
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                // 读完整请求头。
                loop {
                    let n = match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    buffer.extend_from_slice(&chunk[..n]);
                    if buffer.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let mut request_text = String::from_utf8_lossy(&buffer).to_string();
                // 补读 content-length 指定的 body。
                let content_length = request_text
                    .lines()
                    .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
                    .and_then(|line| line.split(':').nth(1))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let head_len = request_text
                    .find("\r\n\r\n")
                    .map(|pos| pos + 4)
                    .unwrap_or(request_text.len());
                while request_text.len() < head_len + content_length {
                    let n = match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    request_text.push_str(&String::from_utf8_lossy(&chunk[..n]));
                }
                seen_for_thread.lock().unwrap().push(request_text);
                // content-length 有值时补读 body（保持脚本简单：忽略内容）。
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nX-QioQio-Contract: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self { port, seen }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for FakeControl {
    fn drop(&mut self) {
        // 测试结束：不 join（监听线程随进程退出；listener drop 后 accept 失败退出）。
    }
}

fn cli(args: &[&str], env_home: Option<&std::path::Path>) -> (i32, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qioqio-cli"));
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = env_home {
        command.env("QIOQIO_HOME", home);
    }
    let output = command.output().expect("spawn qioqio-cli");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

fn temp_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qioqio-cli-it-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn health_prints_json_and_exits_zero() {
    let home = temp_home("health");
    let health_body = r#"{"status":"ok","service":"qioqio-daemon","pid":7,"checked_at":1710000000.0,"summary":{},"contractVersion":1}"#;
    let control = FakeControl::start(vec![(200, health_body.to_string())]);
    let (code, stdout, stderr) = cli(
        &["--port", &control.port.to_string(), "health"],
        Some(&home),
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).expect("stdout is JSON");
    assert_eq!(parsed["service"], "qioqio-daemon");
    assert_eq!(parsed["contractVersion"], 1);
    let requests = control.requests();
    assert!(
        requests[0].starts_with("GET /api/health"),
        "{}",
        requests[0]
    );
    drop(control);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn api_error_envelope_gives_exit_3() {
    let home = temp_home("apierr");
    let body = r#"{"error":"not_implemented","detail":"x","contractVersion":1}"#;
    let control = FakeControl::start(vec![(501, body.to_string())]);
    let (code, stdout, stderr) = cli(
        &[
            "--port",
            &control.port.to_string(),
            "--token",
            "tok",
            "providers",
        ],
        Some(&home),
    );
    assert_eq!(code, 3, "stderr: {stderr}");
    assert!(stdout.is_empty());
    assert!(stderr.contains("not_implemented"), "stderr: {stderr}");
    assert!(control.requests()[0].contains("Authorization: Bearer tok"));
    drop(control);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn unreachable_control_gives_exit_2() {
    let home = temp_home("unreach");
    // 保留端口 1（未监听）；连接必失败。
    let (code, _stdout, stderr) = cli(&["--port", "1", "status"], Some(&home));
    assert_eq!(code, 2, "stderr: {stderr}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn usage_error_gives_exit_1() {
    let home = temp_home("usage");
    let (code, _stdout, stderr) = cli(&["definitely-not-a-command"], Some(&home));
    assert_eq!(code, 1);
    assert!(stderr.contains("unknown command"), "stderr: {stderr}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn dry_run_posts_contract_shape() {
    let home = temp_home("dryrun");
    let body = r#"{"decision":"keep","strategy":{"kind":"keep"},"reason":"known_endpoint","phase":"request","trace":[],"phases":{"pre_tls":{"decision":"keep"},"request":{"decision":"keep"}},"contractVersion":1}"#;
    let control = FakeControl::start(vec![(200, body.to_string())]);
    let (code, stdout, stderr) = cli(
        &[
            "--port",
            &control.port.to_string(),
            "--token",
            "tok",
            "dry-run",
            "--host",
            "api.anthropic.com",
            "--port",
            "443",
            "--path",
            "/v1/messages",
        ],
        Some(&home),
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["decision"], "keep");
    assert!(parsed["phases"]["pre_tls"].is_object());
    let request = &control.requests()[0];
    assert!(request.starts_with("POST /api/rules/dry-run"), "{request}");
    assert!(request.contains("Content-Type: application/json"));
    drop(control);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn ca_init_writes_0600_material_locally() {
    let home = temp_home("ca");
    let (code, stdout, stderr) = cli(&["ca", "init"], Some(&home));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("CA ready"), "stdout: {stdout}");
    let key = home.join("runtime/router/state/ca/qioqio-ca.key");
    let cert = home.join("runtime/router/state/ca/qioqio-ca.crt");
    assert!(key.exists() && cert.exists());
    assert!(qioqio_gateway_cli::ca::key_is_private(&key), "key must be 0600");
    // 复用：第二次 init 不重签（mtime 不变）。
    let before = std::fs::metadata(&cert).unwrap().modified().unwrap();
    thread::sleep(Duration::from_millis(50));
    let (code2, _out, stderr2) = cli(&["ca", "init"], Some(&home));
    assert_eq!(code2, 0, "stderr: {stderr2}");
    let after = std::fs::metadata(&cert).unwrap().modified().unwrap();
    assert_eq!(before, after, "existing CA material must be reused");
    // info 子命令。
    let (code3, stdout3, _) = cli(&["ca", "info"], Some(&home));
    assert_eq!(code3, 0);
    assert!(stdout3.contains("ca cert:"), "stdout: {stdout3}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn config_set_upstream_patches_ports_object() {
    let home = temp_home("cfgset");
    let config_body = r#"{"ports":{"frontend":18080,"mitm":18081,"gateway":8787,"control":18082,"socks":18083,"launchPool":[18100,18199],"upstream":"auto"},"upstream":{"url":"auto"},"ingress":[],"launchAtLogin":false,"contractVersion":1}"#;
    let control = FakeControl::start(vec![
        (200, config_body.to_string()),
        (200, config_body.to_string()),
    ]);
    let (code, _stdout, stderr) = cli(
        &[
            "--port",
            &control.port.to_string(),
            "--token",
            "tok",
            "config",
            "set",
            "--upstream",
            "http://127.0.0.1:7890",
        ],
        Some(&home),
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let second_request = &control.requests()[1];
    assert!(
        second_request.starts_with("PATCH /api/config"),
        "{second_request}"
    );
    assert!(
        second_request.contains("\"upstream\":\"http://127.0.0.1:7890\""),
        "ports object must carry merged upstream: {second_request}"
    );
    drop(control);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn version_flag_prints_and_exits_zero() {
    let home = temp_home("version");
    let (code, stdout, _stderr) = cli(&["--version"], Some(&home));
    assert_eq!(code, 0);
    assert!(stdout.contains("qioqio"), "stdout: {stdout}");
    let _ = std::fs::remove_dir_all(&home);
}
