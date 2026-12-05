//! qioqio-daemon 二进制入口。
//!
//! ```text
//! qioqio-daemon serve [--ephemeral-ports] [--insecure-test-keychain] [--takeover]
//!                     [--log-level debug|info|warn|error]
//! qioqio-daemon ca init
//! qioqio-daemon --version
//! ```
//!
//! `--ephemeral-ports` / `--insecure-test-keychain` 是**测试专用**开关
//! （隔离 QIOQIO_HOME + 临时端口 + 内存 Keychain）；生产路径端口只来自
//! config.json，绝不监听 0。

use std::process::ExitCode;

use qioqio_core::LogLevel;
use qioqio_gateway_daemon::supervisor::ServeOptions;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            // 错误文本只含元数据（不含 token/请求材料）。
            eprintln!("qioqio-daemon: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<u8, String> {
    let mut command = String::new();
    let mut options = ServeOptions::default();
    let mut log_level: Option<LogLevel> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--ephemeral-ports" => options.ephemeral_ports = true,
            "--insecure-test-keychain" => options.test_keychain = true,
            "--takeover" => options.takeover = true,
            "--log-level" => {
                index += 1;
                let value = args.get(index).ok_or("--log-level requires a value")?;
                log_level = Some(parse_log_level(value)?);
            }
            "--version" | "-V" => {
                println!(
                    "qioqio-daemon {} (api-rev {})",
                    qioqio_core::build_id(),
                    qioqio_core::DAEMON_API_REVISION
                );
                return Ok(0);
            }
            "--help" | "-h" => {
                print_help();
                return Ok(0);
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag {other} (see --help)"));
            }
            other => {
                if !command.is_empty() {
                    return Err(format!("unexpected extra argument {other}"));
                }
                command = other.to_string();
                if command == "ca" {
                    // ca 子命令自带参数（init/info），交给 ca_command 解析。
                    return ca_command(&args[index + 1..]);
                }
            }
        }
        index += 1;
    }
    options.log_level = log_level;
    if let Ok(listen_raw) = std::env::var("QIOQIO_QUIC_RELAY_LISTEN")
        && !listen_raw.trim().is_empty()
    {
        options.quic_relay_listen = Some(
            listen_raw
                .trim()
                .parse()
                .map_err(|e| format!("invalid QIOQIO_QUIC_RELAY_LISTEN: {e}"))?,
        );
    }
    if let Ok(up_raw) = std::env::var("QIOQIO_QUIC_RELAY_UPSTREAM")
        && !up_raw.trim().is_empty()
    {
        options.quic_relay_upstream = Some(
            up_raw
                .trim()
                .parse()
                .map_err(|e| format!("invalid QIOQIO_QUIC_RELAY_UPSTREAM: {e}"))?,
        );
    }
    match command.as_str() {
        "serve" => serve(options),
        "ca" => ca_command(&args),
        "" => {
            print_help();
            Ok(0)
        }
        other => Err(format!("unknown command {other} (see --help)")),
    }
}

fn serve(options: ServeOptions) -> Result<u8, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("tokio runtime: {err}"))?;
    let code = runtime.block_on(async move {
        let started = match qioqio_gateway_daemon::start_runtime(options).await {
            Ok(started) => started,
            Err(err) => {
                eprintln!("qioqio-daemon: startup failed: {err}");
                return 1u8;
            }
        };
        let port = started.ports.control;
        eprintln!("qioqio-daemon: control API listening on 127.0.0.1:{port}");
        match started.run_until_shutdown().await {
            Ok(code) => u8::try_from(code).unwrap_or(1),
            Err(err) => {
                eprintln!("qioqio-daemon: fatal: {err}");
                1
            }
        }
    });
    Ok(code)
}

fn ca_command(args: &[String]) -> Result<u8, String> {
    let sub = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .map(String::as_str);
    match sub {
        Some("init") | Some("info") | None => {
            let paths = qioqio_gateway_daemon::Paths::resolve();
            paths.ensure_layout().map_err(|err| err.to_string())?;
            let store = paths.ca_store();
            if sub == Some("info") {
                println!("ca cert: {}", store.cert_path().display());
                println!("ca key:  {}", store.key_path().display());
                println!("exists:  {}", store.cert_path().exists());
                return Ok(0);
            }
            qioqio_gateway_daemon::ca::ensure_ca(&store).map_err(|err| err.to_string())?;
            println!("CA ready: {}", store.cert_path().display());
            println!(
                "note: generating a CA does not trust it; run `qioqio ca trust` when available"
            );
            Ok(0)
        }
        Some(other) => Err(format!("unknown ca subcommand {other}")),
    }
}

fn parse_log_level(value: &str) -> Result<LogLevel, String> {
    match value {
        "debug" => Ok(LogLevel::Debug),
        "info" => Ok(LogLevel::Info),
        "warn" => Ok(LogLevel::Warn),
        "error" => Ok(LogLevel::Error),
        other => Err(format!("unknown log level {other}")),
    }
}

fn print_help() {
    println!("qioqio-daemon {}", qioqio_gateway_daemon::VERSION);
    println!();
    println!("用法: qioqio-daemon <命令>");
    println!();
    println!("命令:");
    println!("  serve                     启动 daemon（services_only；绝不自动接管系统代理）");
    println!("  ca init                   生成本地 CA 材料（0600；不自动信任）");
    println!("  ca info                   显示 CA 存储路径与状态");
    println!();
    println!("serve 选项:");
    println!("  --ephemeral-ports         测试专用：绑定临时端口（真实端口写 runtime-ports.json）");
    println!("  --insecure-test-keychain  测试专用：Keychain 使用内存 fake");
    println!("  --takeover                显式接管请求（本阶段未接线，记录诊断后 services_only）");
    println!("  --log-level <level>       debug|info|warn|error");
    println!("  --version                 打印版本");
}
