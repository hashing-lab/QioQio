use std::process::ExitCode;

use clap::{Parser, Subcommand};
use qioqio_remote_server::collect_server_info;
use qioqio_remote_server::proxy::run_stdio_proxy;
use qioqio_remote_server::server::{RemoteServerConfig, run_server};

#[derive(Debug, Parser)]
#[command(
    name = "qioqio-remote-server",
    version,
    about = "Headless cross-platform persistent remote server and SSH stdio proxy for QioQio"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print build version, protocol version, OS/arch target triple, and host metadata.
    Info {
        /// Output machine-readable JSON (consumed by SSH bootstrapper probes).
        #[arg(long)]
        json: bool,
        /// Instance identifier included in JSON output.
        #[arg(long, default_value = "default")]
        instance: String,
    },
    /// Run the persistent background remote server listening on OS-native local IPC.
    Serve {
        /// Instance identifier (`default` unless isolating multiple servers).
        #[arg(long, default_value = "default")]
        instance: String,
        /// Auto-exit after N idle seconds with zero clients/sessions/PTYs (0 disables timeout).
        #[arg(long, default_value_t = 7200)]
        idle_timeout_secs: u64,
        /// Optional opt-in HTTP+WebSocket bind address for Mobile/Browser Remote Hub (e.g. 127.0.0.1:8788).
        #[arg(long)]
        remote_listen: Option<std::net::SocketAddr>,
        /// Enable reverse LlmTunnel bridge over Mux v2 so workers can borrow the client's local Gateway.
        #[arg(long)]
        enable_llm_tunnel: bool,
    },
    /// Transient SSH stdio proxy bridging stdin/stdout to the persistent local server.
    Proxy {
        /// Instance identifier matching the persistent `serve` daemon.
        #[arg(long, default_value = "default")]
        instance: String,
        /// Handshake nonce echoed inside the Mux v2 sentinel line.
        #[arg(long)]
        nonce: String,
        /// Idle timeout passed when auto-spawning `serve`.
        #[arg(long, default_value_t = 7200)]
        idle_timeout_secs: u64,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    // CRITICAL: all diagnostics MUST go to stderr so stdout remains 100% binary-clean for `proxy`.
    tracing_subscriber::fmt()
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let result = match cli.command {
        Commands::Info { json, instance } => {
            let info = collect_server_info(&instance, 0);
            if json {
                match serde_json::to_string(&info) {
                    Ok(line) => {
                        println!("{line}");
                        Ok(())
                    }
                    Err(e) => Err(qioqio_daemon::DaemonError::Serialization(e)),
                }
            } else {
                println!(
                    "qioqio-remote-server {} ({}, remote-proto v{}, harness-proto v{})",
                    info.server_version,
                    info.target_triple,
                    info.protocol_version,
                    info.harness_protocol_version
                );
                Ok(())
            }
        }
        Commands::Serve {
            instance,
            idle_timeout_secs,
            remote_listen,
            enable_llm_tunnel,
        } => match RemoteServerConfig::for_instance(&instance, idle_timeout_secs) {
            Ok(mut cfg) => {
                cfg.remote_hub_bind = remote_listen;
                cfg.enable_llm_tunnel = enable_llm_tunnel;
                run_server(cfg).await
            }
            Err(e) => Err(e),
        },
        Commands::Proxy {
            instance,
            nonce,
            idle_timeout_secs,
        } => {
            let res = run_stdio_proxy(&instance, &nonce, idle_timeout_secs).await;
            // Exit immediately after proxy teardown so Tokio's blocking `stdin` reader thread
            // cannot wedge shutdown when the remote `serve` daemon closes the IPC side first.
            match res {
                Ok(()) => std::process::exit(0),
                Err(err) => {
                    eprintln!("qioqio-remote-server error: {err}");
                    std::process::exit(1);
                }
            }
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("qioqio-remote-server error: {err}");
            ExitCode::FAILURE
        }
    }
}
