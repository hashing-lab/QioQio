//! CLI `qioqio-harness remote <hub | relay | probe>` subcommand executor.

use std::net::SocketAddr;
use std::sync::Arc;

use qioqio_daemon::{
    DeviceRole, MultiSessionManager, RelayServer, RelayServerConfig, RemoteHubConfig,
    RemoteHubServer, RemoteHubState, SshBootstrapConfig, SshHostSpec,
    default_session_registry_path, probe_remote_host,
};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::commands::{RemoteArgs, RemoteSubcommand};

/// Executes `qioqio-harness remote <hub | relay | probe>`.
pub async fn exec_remote(args: RemoteArgs) -> anyhow::Result<()> {
    match args.command {
        RemoteSubcommand::Probe { host, json } => {
            let spec = SshHostSpec::parse(&host)?;
            let cfg = SshBootstrapConfig::default();
            let probe = probe_remote_host(&spec, &cfg).await?;
            if json {
                let payload = serde_json::json!({
                    "host": spec.destination(),
                    "os": probe.target.os,
                    "arch": probe.target.arch,
                    "target_triple": probe.target.triple_str(),
                    "home_dir": probe.home_dir,
                    "install_root": probe.install_root,
                    "existing_binary": probe.existing_binary,
                    "existing_info": probe.existing_info,
                    "needs_install": probe.needs_install(&cfg.desired_version, cfg.desired_protocol_version),
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!(
                    "Host: {}\nOS/Arch: {} ({})\nInstall Root: {}\nExisting Binary: {}\nNeeds Install: {}",
                    spec.destination(),
                    probe.target.os.as_str(),
                    probe.target.triple_str(),
                    probe.install_root.as_str(),
                    probe
                        .existing_binary
                        .as_ref()
                        .map_or("(not installed)", |p| p.as_str()),
                    probe.needs_install(&cfg.desired_version, cfg.desired_protocol_version),
                );
            }
            Ok(())
        }
        RemoteSubcommand::Relay {
            bind,
            no_pwa,
            web_dist,
            max_rooms,
            max_clients_per_room,
            turn_domain,
            turn_secret,
            turn_stun_port,
            turn_tls_port,
            turn_ttl_secs,
        } => {
            let addr: SocketAddr = bind.parse()?;
            let web_dist_dir = web_dist
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| qioqio_daemon::static_web::validate_web_dist_dir(&p))
                .transpose()?;
            let turn_config = match (turn_domain, turn_secret) {
                (Some(domain), Some(secret)) => qioqio_daemon::TurnRestConfig::new(
                    domain,
                    secret,
                    turn_stun_port,
                    turn_tls_port,
                    turn_ttl_secs,
                ),
                _ => None,
            };
            let turn_desc = turn_config.as_ref().map_or_else(
                || "disabled".to_owned(),
                |t| format!("enabled (stun:{}:{} / turns:{}:{})", t.domain, t.stun_port, t.domain, t.turns_port),
            );
            let cfg = RelayServerConfig {
                serve_pwa: !no_pwa,
                web_dist_dir: web_dist_dir.clone(),
                max_rooms: max_rooms.max(1),
                max_clients_per_room: max_clients_per_room.max(1),
                turn_config,
                ..RelayServerConfig::default()
            };
            let server = RelayServer::bind_with_config(addr, cfg).await?;
            let bound = server.local_addr();
            let shutdown = server.shutdown_handle();
            let shell_desc = if no_pwa {
                "disabled".to_owned()
            } else if let Some(ref dir) = web_dist_dir {
                format!("enabled (web-dist: {})", dir.display())
            } else {
                "enabled (built-in fallback)".to_owned()
            };
            println!(
                "qioqio-relay (zero-knowledge E2EE v2) listening on http://{bound}\n\
                 - Static PWA shell : {shell_desc} (GET /)\n\
                 - Health endpoint  : http://{bound}/api/relay/health\n\
                 - Relay v2 WS      : ws://{bound}/relay/v2/<host_id>?role=host|client\n\
                 - NAT coturn ICE   : {turn_desc}\n\
                 - Tip              : Terminate HTTPS/WSS in front with Caddy, HAProxy, or Nginx for public mobile access."
            );
            let task = tokio::spawn(async move { server.serve().await });
            let _ = tokio::signal::ctrl_c().await;
            let _ = shutdown.send(true);
            let _ = task.await;
            Ok(())
        }
        RemoteSubcommand::Hub {
            bind,
            pair,
            web_dist,
        } => {
            let addr: SocketAddr = bind.parse()?;
            let web_dist_dir = web_dist
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| qioqio_daemon::static_web::validate_web_dist_dir(&p))
                .transpose()?;
            let registry_path = default_session_registry_path(
                std::env::var("QIOQIO_HOME").ok().as_deref(),
                std::env::var("HOME").ok().as_deref(),
            );
            let mut cfg = RemoteHubConfig::loopback(addr.port());
            cfg.bind_addr = addr;
            cfg.session_registry_path = Some(registry_path);
            cfg.web_dist_dir = web_dist_dir;

            let state = RemoteHubState::new(Arc::new(MultiSessionManager::new()), cfg, None);
            let server = RemoteHubServer::bind(Arc::clone(&state)).await?;
            let bound = server.local_addr();
            let hub_state = Arc::clone(&state);
            let server_task = tokio::spawn(async move { server.serve().await });

            println!("QioQio Mobile/Browser Remote Hub listening on http://{bound}");
            if pair {
                let ch = hub_state.pairing.start_pairing()?;
                println!(
                    "Pairing URL : http://{bound}/?pair={}\nPair ID     : {}\nConfirm Code: {}",
                    ch.pair_id, ch.pair_id, ch.confirm_code
                );
            }
            println!(
                "Commands: pair | pending | approve <pair_id> [viewer|operator|admin] | reject <pair_id> | devices | revoke <device_id> | revoke-all | quit"
            );

            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => break,
                    line_res = lines.next_line() => {
                        let Ok(Some(line)) = line_res else { break };
                        let parts: Vec<&str> = line.split_whitespace().collect();
                        match parts.as_slice() {
                            [] => {}
                            ["quit" | "exit"] => break,
                            ["pair"] => match hub_state.pairing.start_pairing() {
                                Ok(ch) => println!(
                                    "Pairing URL: http://{bound}/?pair={} | Code: {}",
                                    ch.pair_id, ch.confirm_code
                                ),
                                Err(e) => eprintln!("pair error: {e}"),
                            },
                            ["pending"] => {
                                for p in hub_state.pairing.list_pending_pairings() {
                                    println!(
                                        "  {}  code={}  status={:?}  device={}",
                                        p.pair_id,
                                        p.confirm_code,
                                        p.status,
                                        p.device_name.as_deref().unwrap_or("(unclaimed)")
                                    );
                                }
                            }
                            ["approve", pair_id, rest @ ..] => {
                                let role = match rest.first().copied() {
                                    Some("viewer") => DeviceRole::Viewer,
                                    Some("admin") => DeviceRole::Admin,
                                    _ => DeviceRole::Operator,
                                };
                                match hub_state.pairing.approve_pairing(pair_id, role) {
                                    Ok(dev) => println!("Approved {} ({}, role={})", dev.device_id, dev.name, dev.role.as_str()),
                                    Err(e) => eprintln!("approve error: {e}"),
                                }
                            }
                            ["reject", pair_id] => {
                                println!("Rejected {pair_id}: {}", hub_state.pairing.reject_pairing(pair_id));
                            }
                            ["devices"] => {
                                for d in hub_state.pairing.list_devices() {
                                    println!("  {}  {}  role={}", d.device_id, d.name, d.role.as_str());
                                }
                            }
                            ["revoke", dev_id] => {
                                println!("Revoked {dev_id}: {}", hub_state.revoke_device(dev_id));
                            }
                            ["revoke-all"] => {
                                let n = hub_state.trigger_kill_switch();
                                println!("Kill switch fired: revoked {n} device(s)");
                            }
                            _ => println!("Unknown command. Use: pair | pending | approve | reject | devices | revoke | revoke-all | quit"),
                        }
                    }
                }
            }

            hub_state.trigger_shutdown();
            let _ = server_task.await;
            Ok(())
        }
    }
}
