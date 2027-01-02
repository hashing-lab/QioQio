use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};
use qioqio_daemon::{
    MissionControlIpcServer, MissionScheduler, MissionSchedulerConfig, SchedulerControlAdapter,
    default_mission_control_ipc_endpoint,
};
use qioqio_gateway_daemon::ServeOptions;
use qioqiod::{
    CloudWorkerMount, DefaultCloudWorkerMount, ProcessMissionUnitExecutor, SubsystemMode,
    UnifiedDaemonExtensions, UnifiedDaemonOptions, UnifiedDaemonRuntime,
    default_session_manifest_path,
};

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
        /// Optional isolated HTTP+MCP bind address for Cloud Web Worker (defaults to 127.0.0.1:18086 when harness runs).
        #[arg(long, env = "QIOQIO_CLOUD_WORKER_LISTEN")]
        cloud_worker_listen: Option<std::net::SocketAddr>,
        /// Disable the embedded Cloud Web Worker broker mount.
        #[arg(long)]
        no_cloud_worker: bool,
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
            cloud_worker_listen,
            no_cloud_worker,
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
            let qioqio_home = std::env::var("QIOQIO_HOME").ok();
            let home = std::env::var("HOME").ok();
            let registry_path = qioqio_daemon::default_session_registry_path(
                qioqio_home.as_deref(),
                home.as_deref(),
            );
            let manifest_path =
                default_session_manifest_path(qioqio_home.as_deref(), home.as_deref());
            let missions_db_path = std::env::var("QIOQIO_MISSIONS_DB")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    qioqio_daemon::default_missions_db_path(
                        qioqio_home.as_deref(),
                        home.as_deref(),
                    )
                });
            let subsystem_mode: SubsystemMode = mode.into();
            let effective_cw_bind = if subsystem_mode.runs_harness() && !no_cloud_worker {
                cloud_worker_listen.or_else(|| {
                    if ephemeral_ports {
                        Some(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
                    } else {
                        Some(qioqio_cloud_worker::DEFAULT_CLOUD_WORKER_BIND)
                    }
                })
            } else {
                None
            };
            let cw_mount: Option<Arc<dyn CloudWorkerMount>> = effective_cw_bind.map(|_| {
                Arc::new(DefaultCloudWorkerMount::from_home(
                    qioqio_home.as_deref(),
                    home.as_deref(),
                )) as Arc<dyn CloudWorkerMount>
            });
            let opts = UnifiedDaemonOptions {
                mode: subsystem_mode,
                gateway,
                session_registry_path: Some(registry_path),
                remote_hub_bind: remote_listen,
            };
            let exts = UnifiedDaemonExtensions {
                session_manifest_path: Some(manifest_path),
                missions_db_path: Some(missions_db_path),
                cloud_worker_bind: effective_cw_bind,
                cloud_worker_mount: cw_mount,
                ..UnifiedDaemonExtensions::default()
            };
            let mut runtime = match UnifiedDaemonRuntime::start_with_extensions(opts, exts).await {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("qioqiod: startup failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let mut mission_control_ipc: Option<MissionControlIpcServer> = None;
            if runtime.mode().runs_harness()
                && let Some(store) = runtime.mission_store().cloned()
            {
                let arc_sched = MissionScheduler::new(
                    store,
                    Arc::new(ProcessMissionUnitExecutor::default()),
                    MissionSchedulerConfig::default(),
                );
                let scheduler = match Arc::try_unwrap(arc_sched) {
                    Ok(mut sched) => {
                        if let Some(mgr) = runtime.harness() {
                            sched = sched.with_multi_session(Arc::clone(mgr));
                        }
                        if let Some(provider) = runtime.cloud_tasks_provider() {
                            sched = sched.with_cloud_tasks_provider(Arc::clone(provider));
                        }
                        Arc::new(sched)
                    }
                    Err(arc) => arc,
                };
                runtime.register_mission_scheduler(Arc::clone(&scheduler));
                let mc_ep = default_mission_control_ipc_endpoint(
                    qioqio_home.as_deref(),
                    home.as_deref(),
                );
                let mc_handler = Arc::new(SchedulerControlAdapter::new(Arc::clone(&scheduler)));
                match MissionControlIpcServer::bind_and_spawn(&mc_ep, mc_handler).await {
                    Ok(srv) => {
                        scheduler.attach_control_host(srv.host());
                        tracing::info!(endpoint = ?mc_ep, "mission-control IPC server listening");
                        mission_control_ipc = Some(srv);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, endpoint = ?mc_ep, "failed binding mission-control IPC server");
                    }
                }
            }
            if runtime.mode().runs_harness() {
                match runtime.recover_persisted_sessions().await {
                    Ok(report)
                        if !report.recovered.is_empty()
                            || !report.conflict_skipped.is_empty()
                            || !report.invalid_skipped.is_empty() =>
                    {
                        tracing::info!(
                            recovered = report.recovered.len(),
                            conflict_skipped = report.conflict_skipped.len(),
                            invalid_skipped = report.invalid_skipped.len(),
                            "persisted session recovery completed"
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "persisted session recovery encountered an error");
                    }
                }
            }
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
            if let Some(cw_addr) = runtime.cloud_worker_addr() {
                tracing::info!(cloud_worker = %cw_addr, "Cloud Web Worker isolated broker listening");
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
            if let Some(mc_ipc) = mission_control_ipc {
                mc_ipc.shutdown().await;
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
