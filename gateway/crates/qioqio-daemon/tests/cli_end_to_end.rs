//! CLI ↔ daemon 端到端：真实 daemon 二进制 + 真实 qioqio-cli 二进制（经
//! Control API + token 文件），验证 CLI 子命令对真实 daemon 的完整往返。
//! 若 CLI 二进制尚未构建则跳过（如实降级，不伪造通过）。

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use support::{cleanup, temp_home, wait_for_file};

fn cli_bin() -> Option<PathBuf> {
    // daemon 测试不含 CLI bin 的 CARGO_BIN_EXE；用 workspace target 布局定位
    // （`cargo test -p qioqio-gateway-daemon -p qioqio-gateway-cli` 会先构建 CLI）。
    let manifest = env!("CARGO_MANIFEST_DIR");
    for rel in ["../../../target/debug/qioqio-cli", "../../target/debug/qioqio-cli"] {
        if let Ok(candidate) = PathBuf::from(manifest).join(rel).canonicalize()
            && candidate.exists()
        {
            return Some(candidate);
        }
    }
    None
}

fn daemon_bin() -> &'static str {
    env!("CARGO_BIN_EXE_qioqio-daemon")
}

#[test]
fn cli_commands_round_trip_against_real_daemon() {
    let Some(cli) = cli_bin() else {
        eprintln!("SKIP: qioqio-cli binary not built (run `cargo build -p qioqio-cli`)");
        return;
    };
    let home = temp_home("cli-e2e");
    let mut daemon = Command::new(daemon_bin())
        .args(["serve", "--ephemeral-ports", "--insecure-test-keychain"])
        .env("QIOQIO_HOME", &home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let ports: serde_json::Value = serde_json::from_str(&wait_for_file(
        &home.join("runtime/router/state/runtime-ports.json"),
        Duration::from_secs(15),
    ))
    .unwrap();
    let port = ports["control"].as_u64().unwrap().to_string();

    // health（匿名）。
    let output = Command::new(&cli)
        .args(["--port", &port, "health"])
        .env("QIOQIO_HOME", &home)
        .output()
        .expect("run cli health");
    assert!(output.status.success(), "health exit: {}", output.status);
    let health: serde_json::Value = serde_json::from_slice(&output.stdout).expect("health JSON");
    assert_eq!(health["service"], "qioqio-daemon");

    // status（token 来自 0600 文件自动发现）。
    let output = Command::new(&cli)
        .args(["--port", &port, "status"])
        .env("QIOQIO_HOME", &home)
        .output()
        .expect("run cli status");
    assert!(output.status.success(), "status exit: {}", output.status);
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).expect("status JSON");
    assert_eq!(status["phase"], "services_only");

    // dry-run（真实 PolicyEvaluator）。
    let output = Command::new(&cli)
        .args([
            "--port",
            &port,
            "dry-run",
            "--host",
            "api.anthropic.com",
            "--port",
            "443",
        ])
        .env("QIOQIO_HOME", &home)
        .output()
        .expect("run cli dry-run");
    assert!(output.status.success(), "dry-run exit: {}", output.status);
    let dry: serde_json::Value = serde_json::from_slice(&output.stdout).expect("dry-run JSON");
    assert_eq!(dry["decision"], "keep");

    // requests（空页）。
    let output = Command::new(&cli)
        .args(["--port", &port, "requests"])
        .env("QIOQIO_HOME", &home)
        .output()
        .expect("run cli requests");
    assert!(output.status.success(), "requests exit: {}", output.status);
    let requests: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("requests JSON");
    assert!(requests["requests"].is_array());

    // shutdown（daemon 优雅退出）。
    let output = Command::new(&cli)
        .args(["--port", &port, "shutdown"])
        .env("QIOQIO_HOME", &home)
        .output()
        .expect("run cli shutdown");
    assert!(output.status.success(), "shutdown exit: {}", output.status);
    let shutdown: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("shutdown JSON");
    assert_eq!(shutdown["status"], "shutting_down");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match daemon.try_wait().expect("daemon wait") {
            Some(status) => {
                assert_eq!(status.code(), Some(0), "daemon must exit 0");
                break;
            }
            None if Instant::now() > deadline => panic!("daemon did not exit after cli shutdown"),
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    // 收尾核对：token 文件 0600。
    let token = home.join("runtime/router/state/control-api-token");
    assert!(
        std::fs::metadata(&token)
            .map(|m| m.permissions().mode() & 0o777 == 0o600)
            .unwrap_or(false),
        "token file 0600"
    );
    cleanup(&home);
}
