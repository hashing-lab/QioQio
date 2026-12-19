//! Minimal standalone `qioqio-relay` binary for lightweight containerized VPS deployments.
//! Serves the runtime Web Companion SPA (`QIOQIO_WEB_DIST`), zero-knowledge E2EE Relay v2 WSS,
//! and ephemeral `coturn` STUN/TURNS HMAC-SHA1 credentials with minimal RAM footprint.

use std::net::SocketAddr;
use std::path::PathBuf;

use qioqio_daemon::{
    DEFAULT_TURN_STUN_PORT, DEFAULT_TURN_TLS_PORT, DEFAULT_TURN_TTL_SECS, RelayServer,
    RelayServerConfig, TurnRestConfig,
};

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn env_u16(key: &str, default: u16) -> u16 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bind = env_or("QIOQIO_RELAY_BIND", "0.0.0.0:9443");
    let mut web_dist: Option<PathBuf> = std::env::var_os("QIOQIO_WEB_DIST")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mut serve_pwa = true;
    let mut max_rooms: usize = 512;
    let mut max_clients_per_room: usize = 16;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => {
                if let Some(v) = args.next() {
                    bind = v;
                }
            }
            "--web-dist" => {
                if let Some(v) = args.next() {
                    web_dist = Some(PathBuf::from(v));
                }
            }
            "--no-pwa" => serve_pwa = false,
            "--max-rooms" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    max_rooms = v;
                }
            }
            "--max-clients-per-room" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    max_clients_per_room = v;
                }
            }
            _ => {}
        }
    }

    let addr: SocketAddr = bind.parse()?;
    let validated_dist = web_dist
        .map(|p| qioqio_daemon::static_web::validate_web_dist_dir(&p))
        .transpose()?;

    let turn_domain = std::env::var("QIOQIO_TURN_DOMAIN").ok();
    let turn_secret = std::env::var("QIOQIO_TURN_SECRET").ok();
    let include_plain_turn = std::env::var("QIOQIO_TURN_PLAIN_ENABLED")
        .ok()
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
        .unwrap_or(true);
    let turn_config = match (turn_domain, turn_secret) {
        (Some(d), Some(s)) => TurnRestConfig::new(
            d,
            s,
            env_u16("QIOQIO_TURN_STUN_PORT", DEFAULT_TURN_STUN_PORT),
            env_u16("QIOQIO_TURN_TLS_PORT", DEFAULT_TURN_TLS_PORT),
            env_u64("QIOQIO_TURN_TTL_SECS", DEFAULT_TURN_TTL_SECS),
        )
        .map(|cfg| cfg.with_plain_turn(include_plain_turn)),
        _ => None,
    };

    let turn_summary = turn_config.as_ref().map_or_else(
        || "disabled".to_owned(),
        |t| format!("stun:{}:{} / turns:{}:{}", t.domain, t.stun_port, t.domain, t.turns_port),
    );
    let cfg = RelayServerConfig {
        serve_pwa,
        web_dist_dir: validated_dist.clone(),
        max_rooms: max_rooms.max(1),
        max_clients_per_room: max_clients_per_room.max(1),
        turn_config,
        ..RelayServerConfig::default()
    };

    let server = RelayServer::bind_with_config(addr, cfg).await?;
    let bound = server.local_addr();
    let shutdown = server.shutdown_handle();
    println!(
        "qioqio-relay listening on http://{bound} | web-dist: {} | coturn: {turn_summary}",
        validated_dist
            .as_ref()
            .map_or_else(|| "built-in".to_owned(), |d| d.display().to_string()),
    );

    let task = tokio::spawn(async move { server.serve().await });
    let _ = tokio::signal::ctrl_c().await;
    let _ = shutdown.send(true);
    let _ = task.await;
    Ok(())
}
