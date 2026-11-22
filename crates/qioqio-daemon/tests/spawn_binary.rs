//! 进程级集成测试：spawn 真实 `qioqio-daemon` 二进制（临时 QIOQIO_HOME +
//! `--ephemeral-ports --insecure-test-keychain`），验证 SIGTERM 优雅退出
//! （exit 0）、`POST /api/shutdown` 优雅退出、单实例拒绝、token/config
//! 0600。绝不触碰系统设置。

mod support;

use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use support::{cleanup, http_request, temp_home, wait_for_file};

fn daemon_bin() -> &'static str {
    env!("CARGO_BIN_EXE_qioqio-daemon")
}

struct SpawnedDaemon {
    child: Child,
    port: u16,
    token: String,
}

fn spawn_daemon(home: &std::path::Path) -> SpawnedDaemon {
    let mut child = Command::new(daemon_bin())
        .args(["serve", "--ephemeral-ports", "--insecure-test-keychain"])
        .env("QIOQIO_HOME", home)
        .env("QIOQIO_LOG_LEVEL", "error")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn qioqio-daemon serve");
    let ports_file = home.join("runtime/router/state/runtime-ports.json");
    let _ = wait_for_file(&ports_file, Duration::from_secs(15));
    let ports: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&ports_file).unwrap()).unwrap();
    let port = ports["control"].as_u64().unwrap() as u16;
    // 等待 health 可达（真实监听就绪）。
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let path = home.join("runtime/router/state/control-api-token");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let token = text.trim().to_string();
            if !token.is_empty() {
                return SpawnedDaemon { child, port, token };
            }
        }
        if Instant::now() > deadline || child.try_wait().ok().flatten().is_some() {
            panic!("daemon did not become ready");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Drop for SpawnedDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn file_mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn wait_exit(child: &mut Child, timeout: Duration) -> Option<i32> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("wait status") {
            Some(status) => return status.code(),
            None if Instant::now() > deadline => return None,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

#[test]
fn binary_sigterm_exits_zero_with_0600_files() {
    let home = temp_home("bin-sigterm");
    {
        let mut daemon = spawn_daemon(&home);
        // 匿名 health（真实进程 + 真实端口）。
        let response = tokio_block(daemon.port, "GET", "/api/health", None, None);
        assert_eq!(response.status, 200, "{}", response.body);
        assert!(response.body.contains("\"service\":\"qioqio-daemon\""));
        // 0600 审计。
        assert_eq!(
            file_mode(&home.join("runtime/router/state/control-api-token")),
            0o600
        );
        assert_eq!(file_mode(&home.join("config.json")), 0o600);
        // SIGTERM → 优雅退出（exit 0）。
        send_sigterm(daemon.child.id());
        let code = wait_exit(&mut daemon.child, Duration::from_secs(10));
        assert_eq!(code, Some(0), "SIGTERM must exit 0, got {code:?}");
    }
    cleanup(&home);
}

#[test]
fn binary_shutdown_endpoint_exits_zero() {
    let home = temp_home("bin-shutdown");
    {
        let mut daemon = spawn_daemon(&home);
        let response = tokio_block(
            daemon.port,
            "POST",
            "/api/shutdown",
            Some(&daemon.token),
            None,
        );
        assert_eq!(response.status, 202, "{}", response.body);
        let code = wait_exit(&mut daemon.child, Duration::from_secs(10));
        assert_eq!(code, Some(0), "shutdown endpoint must exit 0, got {code:?}");
    }
    cleanup(&home);
}

#[test]
fn binary_second_instance_is_rejected() {
    let home = temp_home("bin-single");
    {
        let mut first = spawn_daemon(&home);
        let output = Command::new(daemon_bin())
            .args(["serve", "--ephemeral-ports", "--insecure-test-keychain"])
            .env("QIOQIO_HOME", &home)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("spawn second daemon");
        assert!(
            !output.status.success(),
            "second instance must fail; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("instance lock") || stderr.contains("startup failed"),
            "rejection message should mention the instance lock: {stderr}"
        );
        // 第一个进程仍在服务。
        let response = tokio_block(first.port, "GET", "/api/health", None, None);
        assert_eq!(response.status, 200);
        send_sigterm(first.child.id());
        let code = wait_exit(&mut first.child, Duration::from_secs(10));
        assert_eq!(code, Some(0));
    }
    cleanup(&home);
}

fn send_sigterm(pid: u32) {
    // 只向本测试 spawn 的子进程发 SIGTERM；无 shell、无全局影响。
    let output = Command::new("/bin/kill")
        .args(["-TERM", &pid.to_string()])
        .output()
        .expect("kill");
    assert!(output.status.success(), "kill -TERM failed");
}

/// 测试进程内的单线程 tokio runtime（spawn 测试本身是同步 #[test]）。
fn tokio_block(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> support::RawResponse {
    tokio_run(async move { http_request(port, method, path, token, body).await })
}

fn tokio_run<F: std::future::Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(future)
}
