use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use qioqio_gateway_daemon::ServeOptions;
use qioqiod::{SubsystemMode, UnifiedDaemonOptions, UnifiedDaemonRuntime};

#[derive(Debug, Parser)]
#[command(
    name = "qioqiod",
    version,
    about = "QioQio v0.8 unified daemon hosting Harness multi-session host and Gateway control/data plane"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    Unified,
    Harness,
    Gateway,
}

impl From<ModeArg> for SubsystemMode {
    fn from(value: ModeArg) -> Self {
        match value {
            ModeArg::Unified => Self::Unified,
            ModeArg::Harness => Self::HarnessOnly,
            ModeArg::Gateway => Self::GatewayOnly,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the unified QioQio daemon.
    Serve {
        /// Subsystems to activate (`unified`, `harness`, or `gateway`).
        #[arg(long, value_enum, default_value_t = ModeArg::Unified)]
        mode: ModeArg,
        /// Bind ephemeral ports for gateway listeners (test/dev use only).
        #[arg(long)]
        ephemeral_ports: bool,
        /// Use in-memory test keychain for gateway (test/dev use only).
        #[arg(long)]
        insecure_test_keychain: bool,
        /// Opt-in HTTP+WebSocket bind address for Mobile/Browser Remote Hub (default OFF).
        #[arg(long)]
        remote_listen: Option<std::net::SocketAddr>,
    },
    /// Print unified daemon and gateway contract versions and build identity.
    Info {
        /// Output machine-readable JSON build identity (includes source fingerprint & binary SHA-256).
        #[arg(long)]
        json: bool,
    },
}

const DAEMON_SOURCE_FP: &str = env!("QIOQIO_DAEMON_SOURCE_FP");
const BUILD_PROFILE: &str = env!("QIOQIO_BUILD_PROFILE");
const BUILD_TIMESTAMP: &str = env!("QIOQIO_BUILD_TIMESTAMP");
const GIT_SHA: &str = env!("QIOQIO_GIT_SHA");

fn escape_json_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn executable_file_stamp(path: &std::path::Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Some(format!(
            "u:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.len(),
            mtime_nanos
        ))
    }
    #[cfg(not(unix))]
    {
        Some(format!("w:{}:{}", meta.len(), mtime_nanos))
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let exe_path = std::env::current_exe().ok();
    let binary_stamp = exe_path.as_deref().and_then(executable_file_stamp);
    let build_ts = BUILD_TIMESTAMP.parse::<u64>().unwrap_or(0);

    match cli.command {
        Commands::Info { json } => {
            if json {
                let bin_path_json = exe_path
                    .as_ref()
                    .map(|p| format!("\"{}\"", escape_json_str(&p.display().to_string())))
                    .unwrap_or_else(|| "null".to_owned());
                let stamp_json = binary_stamp
                    .as_deref()
                    .map(|s| format!("\"{}\"", escape_json_str(s)))
                    .unwrap_or_else(|| "null".to_owned());
                println!(
                    "{{\"component\":\"daemon\",\"version\":\"{}\",\"source_fingerprint\":\"{}\",\"build_profile\":\"{}\",\"build_timestamp\":{},\"git_sha\":\"{}\",\"harness_protocol_version\":{},\"api_revision\":{},\"binary_path\":{},\"binary_stamp\":{},\"binary_sha256\":null}}",
                    escape_json_str(env!("CARGO_PKG_VERSION")),
                    escape_json_str(DAEMON_SOURCE_FP),
                    escape_json_str(BUILD_PROFILE),
                    build_ts,
                    escape_json_str(GIT_SHA),
                    qioqio_daemon::PROTOCOL_VERSION,
                    qioqio_gateway_core::DAEMON_API_REVISION,
                    bin_path_json,
                    stamp_json,
                );
            } else {
                println!(
                    "qioqiod {} (fp {}, profile {}, harness-proto v{}, gateway-api-rev {})",
                    env!("CARGO_PKG_VERSION"),
                    DAEMON_SOURCE_FP,
                    BUILD_PROFILE,
                    qioqio_daemon::PROTOCOL_VERSION,
                    qioqio_gateway_core::DAEMON_API_REVISION
                );
            }
            ExitCode::SUCCESS
        }
        Commands::Serve {
            mode,
            ephemeral_ports,
            insecure_test_keychain,
            remote_listen,
        } => {
            let gateway = ServeOptions {
                ephemeral_ports,
                test_keychain: insecure_test_keychain,
                source_fingerprint: Some(DAEMON_SOURCE_FP.to_owned()),
                binary_sha256: binary_stamp,
                build_profile: Some(BUILD_PROFILE.to_owned()),
                build_timestamp: Some(build_ts),
                ..ServeOptions::default()
            };
            let registry_path = qioqio_daemon::default_session_registry_path(
                std::env::var("QIOQIO_HOME").ok().as_deref(),
                std::env::var("HOME").ok().as_deref(),
            );
            let opts = UnifiedDaemonOptions {
                mode: mode.into(),
                gateway,
                session_registry_path: Some(registry_path),
                remote_hub_bind: remote_listen,
            };
            let runtime = match UnifiedDaemonRuntime::start(opts).await {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("qioqiod: startup failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if let Some(ports) = runtime.gateway_ports() {
                tracing::info!(
                    control_port = ports.control,
                    frontend_port = ports.frontend,
                    source_fp = DAEMON_SOURCE_FP,
                    "gateway subsystem listening"
                );
            }
            if runtime.harness().is_some() {
                tracing::info!("harness multi-session manager ready");
            }
            if let Some(hub_addr) = runtime.remote_hub_addr() {
                tracing::info!(remote_hub = %hub_addr, "mobile/browser Remote Hub listening");
            }

            #[cfg(unix)]
            {
                let mut sigterm =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
                tokio::select! {
                    res = tokio::signal::ctrl_c() => {
                        if let Err(err) = res {
                            tracing::warn!(error = %err, "failed awaiting ctrl-c");
                        }
                    }
                    _ = async {
                        if let Some(ref mut s) = sigterm {
                            let _ = s.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        tracing::info!("received SIGTERM; shutting down qioqiod");
                    }
                    () = runtime.wait_for_shutdown_request() => {
                        tracing::info!("received API shutdown request; shutting down qioqiod");
                    }
                }
            }
            #[cfg(not(unix))]
            {
                tokio::select! {
                    res = tokio::signal::ctrl_c() => {
                        if let Err(err) = res {
                            tracing::warn!(error = %err, "failed awaiting ctrl-c");
                        }
                    }
                    () = runtime.wait_for_shutdown_request() => {
                        tracing::info!("received API shutdown request; shutting down qioqiod");
                    }
                }
            }
            match runtime.shutdown().await {
                Ok(0) => ExitCode::SUCCESS,
                Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                Err(err) => {
                    eprintln!("qioqiod: shutdown error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}
