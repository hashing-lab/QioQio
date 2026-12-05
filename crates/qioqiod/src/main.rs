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
    },
    /// Print unified daemon and gateway contract versions.
    Info,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Info => {
            println!(
                "qioqiod {} (harness-proto v{}, gateway-api-rev {})",
                env!("CARGO_PKG_VERSION"),
                qioqio_daemon::PROTOCOL_VERSION,
                qioqio_gateway_core::DAEMON_API_REVISION
            );
            ExitCode::SUCCESS
        }
        Commands::Serve {
            mode,
            ephemeral_ports,
            insecure_test_keychain,
        } => {
            let gateway = ServeOptions {
                ephemeral_ports,
                test_keychain: insecure_test_keychain,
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
                    "gateway subsystem listening"
                );
            }
            if runtime.harness().is_some() {
                tracing::info!("harness multi-session manager ready");
            }

            if let Err(err) = tokio::signal::ctrl_c().await {
                tracing::warn!(error = %err, "failed awaiting ctrl-c");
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
