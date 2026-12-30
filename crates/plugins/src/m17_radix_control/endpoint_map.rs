//! Single Source of Truth (SSOT) for URI authority parsing, `primary_hosts` alias expansion,
//! and `local_tunnels` endpoint normalization, surface rewriting, and retroactive state migration.
//!
//! Shared by `state.rs`, `semantic_mapper.rs`, and `cyber_extractor/` so endpoint/alias rules
//! never drift across files.

use std::collections::{BTreeMap, BTreeSet};

use super::observer::canonicalize_surface_with_aliases;
use super::state::{FrontierEntry, FrontierStatus, ScopedObservation, entry_matches_key};

pub(crate) fn normalize_local_tunnel_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (raw_host, raw_port) = trimmed.rsplit_once(':')?;
    let port: u16 = raw_port.parse().ok().filter(|&p| p > 0)?;
    let host_l = raw_host.trim_matches(['[', ']']).to_ascii_lowercase();
    if host_l.is_empty() {
        return None;
    }
    let norm_host = match host_l.as_str() {
        "localhost" | "0.0.0.0" | "::1" | "::" => "127.0.0.1",
        other => other,
    };
    Some(format!("{norm_host}:{port}"))
}

pub(crate) fn normalize_remote_tunnel_target(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (raw_host, raw_port) = trimmed.rsplit_once(':')?;
    let port: u16 = raw_port.parse().ok().filter(|&p| p > 0)?;
    let host_l = raw_host.trim_matches(['[', ']']).to_ascii_lowercase();
    if host_l.is_empty()
        || matches!(
            host_l.as_str(),
            "localhost" | "127.0.0.1" | "0.0.0.0" | "::1" | "::"
        )
    {
        return None;
    }
    Some(format!("{host_l}:{port}"))
}

pub(crate) fn http_surface_to_tcp_key(surface: &str) -> Option<String> {
    let (scheme, rest) = surface.split_once("://")?;
    let default_port = if scheme.eq_ignore_ascii_case("http") {
        80u16
    } else if scheme.eq_ignore_ascii_case("https") {
        443u16
    } else {
        return None;
    };
    let auth = rest.split('/').next().unwrap_or("");
    let host_port = auth.rsplit_once('@').map_or(auth, |(_, hp)| hp);
    if host_port.is_empty() || host_port.starts_with('[') {
        return None;
    }
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok_and(|n| n > 0) => (h, p.to_owned()),
        _ => (host_port, default_port.to_string()),
    };
    if host.is_empty() {
        return None;
    }
    Some(format!("{}:{port}", host.to_ascii_lowercase()))
}

pub(crate) fn http_surface_path(surface: &str) -> Option<&str> {
    let (scheme, rest) = surface.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    match rest.find('/') {
        Some(idx) => Some(&rest[idx..]),
        None => Some("/"),
    }
}

pub(crate) fn rewrite_http_surface_authority(surface: &str, new_host_port: &str) -> Option<String> {
    let (scheme, rest) = surface.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let path = match rest.find('/') {
        Some(idx) => &rest[idx..],
        None => "/",
    };
    Some(format!("{scheme}://{new_host_port}{path}"))
}

pub(crate) fn surface_to_host_port(surface: &str) -> Option<String> {
    if let Some(rest) = surface.strip_prefix("tcp://") {
        let authority = rest.split('/').next().unwrap_or("");
        return normalize_local_tunnel_key(authority);
    }
    if let Some(hp) = http_surface_to_tcp_key(surface) {
        return normalize_local_tunnel_key(&hp);
    }
    let (_, rest) = surface.split_once("://")?;
    let auth = rest.split('/').next().unwrap_or("");
    let host_port = auth.rsplit_once('@').map_or(auth, |(_, hp)| hp);
    normalize_local_tunnel_key(host_port)
}

/// Parses `<scheme>://[userinfo@]host[:port][/path]` into `(scheme, host, explicit_port, http_path)`.
pub(crate) fn extract_uri_parts(
    surface: &str,
) -> Option<(String, String, Option<String>, Option<String>)> {
    let (scheme, rest) = surface.split_once("://")?;
    let scheme_l = scheme.to_ascii_lowercase();
    let (auth, path) = rest
        .find('/')
        .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    let host_port = auth.rsplit_once('@').map_or(auth, |(_, hp)| hp);
    if host_port.is_empty() {
        return None;
    }
    let (host, explicit_port) = match host_port.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok_and(|n| n > 0) => (
            h.trim_matches(['[', ']']).to_ascii_lowercase(),
            Some(p.to_owned()),
        ),
        _ => (host_port.trim_matches(['[', ']']).to_ascii_lowercase(), None),
    };
    let norm_path = if matches!(scheme_l.as_str(), "http" | "https") {
        let clean = path.split(['?', '#']).next().unwrap_or(path);
        let p = if clean.is_empty() {
            "/"
        } else if clean.len() > 1 {
            clean.trim_end_matches('/')
        } else {
            clean
        };
        Some(p.to_ascii_lowercase())
    } else {
        None
    };
    Some((scheme_l, host, explicit_port, norm_path))
}

pub(crate) fn resolve_primary_alias_hosts(host: &str, primary_hosts: &[String]) -> Vec<String> {
    if host == "primary" {
        if let Some(h) = primary_hosts.first() {
            return vec![h.clone(), host.to_owned()];
        }
    } else if let Some(rest) = host.strip_prefix("primary-")
        && let Ok(idx) = rest.parse::<usize>()
        && let Some(h) = primary_hosts.get(idx)
    {
        return vec![h.clone(), host.to_owned()];
    }
    vec![host.to_owned()]
}

pub(crate) fn expand_remote_primary_alias(remote: &str, primary_hosts: &[String]) -> String {
    let Some((host, port)) = remote.trim().rsplit_once(':') else {
        return remote.to_owned();
    };
    let host_l = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if host_l == "primary"
        && let Some(h) = primary_hosts.first()
    {
        return format!("{h}:{port}");
    }
    if let Some(rest) = host_l.strip_prefix("primary-")
        && let Ok(idx) = rest.parse::<usize>()
        && let Some(h) = primary_hosts.get(idx)
    {
        return format!("{h}:{port}");
    }
    remote.to_owned()
}

pub(crate) fn map_surface_to_remote(
    surface: &str,
    remote_hp: &str,
    primary_hosts: &[String],
) -> String {
    if let Some(rewritten) = rewrite_http_surface_authority(surface, remote_hp) {
        canonicalize_surface_with_aliases(&rewritten, primary_hosts)
    } else {
        canonicalize_surface_with_aliases(&format!("tcp://{remote_hp}"), primary_hosts)
    }
}

/// Maps a surface referencing a known `local_tunnels` endpoint to its canonical remote surface,
/// or returns `None` for unmapped dynamic proxy listeners (`None` remote) that must not enter
/// or be reopened in the frontier.
pub(crate) fn resolve_surface_through_tunnels(
    raw_surface: &str,
    local_tunnels: &BTreeMap<String, Option<String>>,
    primary_hosts: &[String],
) -> Option<String> {
    let surface = canonicalize_surface_with_aliases(raw_surface, primary_hosts);
    if surface.is_empty() {
        return None;
    }
    if let Some(hp) = surface_to_host_port(&surface)
        && let Some(remote_opt) = local_tunnels.get(&hp)
    {
        let remote_hp = remote_opt.as_deref()?;
        let mapped = map_surface_to_remote(&surface, remote_hp, primary_hosts);
        return (!mapped.is_empty()).then_some(mapped);
    }
    Some(surface)
}

/// Retroactively rewrites or prunes existing observations matching `local_key` once a tunnel
/// mapping is learned, deduplicating `(surface, identity, condition)` tuples in place.
pub(crate) fn migrate_observations_for_tunnel(
    observations: &mut Vec<ScopedObservation>,
    local_key: &str,
    resolved_remote: Option<&str>,
    primary_hosts: &[String],
) -> bool {
    let mut migrated = Vec::with_capacity(observations.len());
    let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut changed = false;
    for mut obs in std::mem::take(observations) {
        if surface_to_host_port(&obs.surface).as_deref() == Some(local_key) {
            changed = true;
            if let Some(rem_hp) = resolved_remote {
                obs.surface = map_surface_to_remote(&obs.surface, rem_hp, primary_hosts);
            } else {
                continue;
            }
        }
        let dedup_key = (
            obs.surface.clone(),
            obs.identity.clone(),
            obs.condition.clone(),
        );
        if seen.insert(dedup_key) {
            migrated.push(obs);
        } else {
            changed = true;
        }
    }
    *observations = migrated;
    changed
}

/// Retroactively prunes `Unexplored` `tcp://<local_key>` entries and rewrites/prunes any
/// `Reopened` or `tcp://` frontier entries matching `local_key`.
pub(crate) fn migrate_frontier_for_tunnel(
    frontier: &mut Vec<FrontierEntry>,
    local_key: &str,
    resolved_remote: Option<&str>,
    primary_hosts: &[String],
) -> bool {
    let mut migrated: Vec<FrontierEntry> = Vec::with_capacity(frontier.len());
    let mut changed = false;
    for mut entry in std::mem::take(frontier) {
        let hits_tunnel = surface_to_host_port(&entry.surface).as_deref() == Some(local_key);
        if hits_tunnel {
            if entry.status == FrontierStatus::Unexplored && entry.surface.starts_with("tcp://") {
                changed = true;
                continue;
            }
            if entry.status == FrontierStatus::Reopened || entry.surface.starts_with("tcp://") {
                changed = true;
                if let Some(rem_hp) = resolved_remote {
                    entry.surface = map_surface_to_remote(&entry.surface, rem_hp, primary_hosts);
                } else {
                    continue;
                }
            }
        }
        if let Some(existing) = migrated
            .iter_mut()
            .find(|e| entry_matches_key(e, &entry.surface, &entry.condition, &entry.vantage))
        {
            existing.priority = existing.priority.max(entry.priority);
            if entry.status == FrontierStatus::Reopened
                && existing.status != FrontierStatus::Reopened
            {
                existing.status = FrontierStatus::Reopened;
                existing.reopen_count = existing.reopen_count.max(entry.reopen_count);
                if existing.reopened_by_identity.is_none() {
                    existing.reopened_by_identity = entry.reopened_by_identity;
                }
            }
            changed = true;
        } else {
            migrated.push(entry);
        }
    }
    *frontier = migrated;
    changed
}
