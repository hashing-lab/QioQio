//! Protocol-level Layer-1 `0ms` signal extractor adapter for `ExtractorMode::Cyber`.
//!
//! Focuses strictly on durable protocol-level primitives (HTTP URLs/status/cookies/JWT,
//! standard non-HTTP scheme URIs, SSH/SOCKS/socat local port-forward aliases, standard
//! Kerberos `klist`/`KRB5CCNAME`, and service banners). Non-standard CLI tools and custom
//! agent scripts are handled out-of-band by Layer-2 `SemanticMapper`.

mod http_auth;
mod tunnels;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::endpoint_map::normalize_local_tunnel_key;
use super::observer::{
    ExtractedSignals, ExtractionContext, NewSurfaceSignal, ObservationExtractor, ObservedOutcome,
    canonicalize_surface,
};
use super::state::{FrontierStatus, IdentityScope, OutcomeClass};

use self::http_auth::{
    clean_extracted_url, extract_final_http_status, extract_fingerprint_cues, extract_host_port,
    extract_identities, extract_origin, http_status_line_regex, infer_active_identity,
    infer_http_method, is_error_echo_line, is_http_access_log_line, is_in_scope_body_url,
    looks_like_completed_http_fetch, looks_like_transport_failure, parse_goal_submit_output,
    route_hint_regex, url_regex,
};
use self::tunnels::{
    extract_local_tunnels, extract_non_http_protocol_targets, filter_non_diagnostic_shell_clauses,
    has_transport_error_text, host_port_regex, is_socket_state_diagnostic_line,
    is_tunnel_listener_output_line, is_valid_ipv4_host, non_http_auth_denied,
    strip_tunnel_declaration_spans,
};

fn is_non_exec_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "read"
            | "write"
            | "edit"
            | "apply_patch"
            | "hashline_edit"
            | "ls"
            | "glob"
            | "grep"
            | "audited_rg"
            | "ast_grep_wrapper"
            | "asset_write"
            | "asset_search"
            | "skill_load"
            | "tool_search"
            | "todo"
            | "update_plan"
    ) || tool_name.starts_with("fact_")
        || tool_name.starts_with("todo_")
}

/// Default Layer-1 `ObservationExtractor` registered when `ExtractorMode::Cyber` is active.
pub struct CyberObservationExtractor;

impl ObservationExtractor for CyberObservationExtractor {
    fn name(&self) -> &'static str {
        "cyber_protocol"
    }

    fn extract(&self, ctx: &ExtractionContext<'_>) -> ExtractedSignals {
        extract_cyber_signals_with_tunnels(
            ctx.tool_name,
            ctx.args,
            ctx.output,
            ctx.is_error,
            ctx.known_identities,
            ctx.known_tunnels,
            ctx.step,
        )
    }
}

pub fn extract_cyber_signals(
    tool_name: &str,
    args: &Value,
    output: &str,
    is_error: bool,
    known_identities: &[IdentityScope],
    step: usize,
) -> ExtractedSignals {
    let empty_tunnels = BTreeMap::new();
    extract_cyber_signals_with_tunnels(
        tool_name,
        args,
        output,
        is_error,
        known_identities,
        &empty_tunnels,
        step,
    )
}

pub fn extract_cyber_signals_with_tunnels(
    tool_name: &str,
    args: &Value,
    output: &str,
    is_error: bool,
    known_identities: &[IdentityScope],
    known_tunnels: &BTreeMap<String, Option<String>>,
    _step: usize,
) -> ExtractedSignals {
    if tool_name.starts_with("fact_") || matches!(tool_name, "web_search" | "web_fetch") {
        return ExtractedSignals::default();
    }

    let mut signals = ExtractedSignals::default();
    let args_text = serde_json::to_string(args).unwrap_or_default();
    let is_exec_tool = !is_non_exec_tool(tool_name);

    if is_exec_tool {
        parse_goal_submit_output(&args_text, output, &mut signals);
    }

    let mut args_urls: BTreeSet<String> = BTreeSet::new();
    let mut args_urls_ordered: Vec<String> = Vec::new();
    let mut args_origins: BTreeSet<String> = BTreeSet::new();
    let mut discovered_urls: BTreeSet<String> = BTreeSet::new();
    for m in url_regex().find_iter(&args_text) {
        if let Some(norm) = clean_extracted_url(m.as_str()) {
            if let Some(orig) = extract_origin(&norm) {
                args_origins.insert(orig);
            }
            if args_urls.insert(norm.clone()) {
                args_urls_ordered.push(norm.clone());
            }
            discovered_urls.insert(norm);
        }
    }
    let mut body_urls: BTreeSet<String> = BTreeSet::new();
    for line in output.lines() {
        if is_error_echo_line(line) {
            continue;
        }
        for m in url_regex().find_iter(line) {
            if let Some(norm) = clean_extracted_url(m.as_str()) {
                body_urls.insert(norm.clone());
                if (!is_error || !args_urls.is_empty()) && is_in_scope_body_url(&norm, &args_origins)
                {
                    discovered_urls.insert(norm);
                }
            }
        }
    }

    let method_cond = infer_http_method(&args_text);
    let active_identity = infer_active_identity(&args_text, known_identities);
    let explicit_status_lines: Vec<u16> = http_status_line_regex()
        .captures_iter(output)
        .filter_map(|c| c.get(1).and_then(|m| m.as_str().parse::<u16>().ok()))
        .collect();
    let completed_silent_fetch = looks_like_completed_http_fetch(&args_text, output, is_error);
    let transport_failed_fetch = looks_like_transport_failure(&args_text, output);

    let mut observed_outcomes: Vec<(String, Option<u16>, OutcomeClass)> = Vec::new();
    if is_exec_tool {
        if args_urls_ordered.len() == 1 {
            let target = args_urls_ordered[0].clone();
            if let Some(code) = extract_final_http_status(output) {
                observed_outcomes.push((target, Some(code), OutcomeClass::from_status_code(code)));
            } else if completed_silent_fetch {
                observed_outcomes.push((target, None, OutcomeClass::Success));
            } else if transport_failed_fetch {
                observed_outcomes.push((target, None, OutcomeClass::TransientError));
            }
        } else if args_urls_ordered.len() > 1 {
            if explicit_status_lines.len() == args_urls_ordered.len() {
                for (url, code) in args_urls_ordered
                    .iter()
                    .zip(explicit_status_lines.iter().copied())
                {
                    observed_outcomes.push((
                        url.clone(),
                        Some(code),
                        OutcomeClass::from_status_code(code),
                    ));
                }
            } else if completed_silent_fetch {
                for url in &args_urls_ordered {
                    observed_outcomes.push((url.clone(), None, OutcomeClass::Success));
                }
            } else if transport_failed_fetch {
                for url in &args_urls_ordered {
                    observed_outcomes.push((url.clone(), None, OutcomeClass::TransientError));
                }
            }
        } else if let Some(body_target) = body_urls
            .iter()
            .find(|u| is_in_scope_body_url(u, &args_origins))
            .cloned()
            && let Some(code) = extract_final_http_status(output)
        {
            observed_outcomes.push((
                body_target,
                Some(code),
                OutcomeClass::from_status_code(code),
            ));
        }
    }
    let observed_set: BTreeSet<&str> = observed_outcomes
        .iter()
        .map(|(u, _, _)| u.as_str())
        .collect();

    for url in &discovered_urls {
        if observed_set.contains(url.as_str()) {
            continue;
        }
        let prio = if args_urls.contains(url) || is_in_scope_body_url(url, &args_origins) {
            80
        } else {
            50
        };
        signals.surfaces.push(NewSurfaceSignal {
            surface: url.clone(),
            condition: method_cond.clone(),
            vantage: String::new(),
            priority: prio,
            status: FrontierStatus::Unexplored,
        });
    }

    if let Some(base_origin) = args_origins
        .iter()
        .next()
        .cloned()
        .or_else(|| {
            discovered_urls
                .iter()
                .filter(|u| is_in_scope_body_url(u, &args_origins))
                .find_map(|u| extract_origin(u))
        })
    {
        for line in output.lines().filter(|l| !is_http_access_log_line(l)) {
            for cap in route_hint_regex().captures_iter(line) {
                let verb = cap.get(1).map(|m| m.as_str()).unwrap_or("GET");
                let path = cap.get(2).map(|m| m.as_str()).unwrap_or("");
                if path.len() > 1 {
                    let full = canonicalize_surface(&format!("{base_origin}{path}"));
                    let cond = if verb.eq_ignore_ascii_case("location:") {
                        "method:GET".to_owned()
                    } else {
                        format!("method:{}", verb.to_ascii_uppercase())
                    };
                    signals.surfaces.push(NewSurfaceSignal {
                        surface: full,
                        condition: cond,
                        vantage: String::new(),
                        priority: 78,
                        status: FrontierStatus::Unexplored,
                    });
                }
            }
        }
    }

    let http_host_ports: BTreeSet<String> = discovered_urls
        .iter()
        .filter_map(|u| extract_host_port(u))
        .filter_map(|hp| normalize_local_tunnel_key(&hp))
        .collect();
    let newly_discovered_tunnels = if is_exec_tool {
        extract_local_tunnels(&args_text, output)
    } else {
        BTreeMap::new()
    };
    let mut effective_tunnels = known_tunnels.clone();
    for (local_hp, remote_hp) in &newly_discovered_tunnels {
        match effective_tunnels.get_mut(local_hp) {
            Some(existing) => {
                if remote_hp.is_some() {
                    *existing = remote_hp.clone();
                }
            }
            None => {
                effective_tunnels.insert(local_hp.clone(), remote_hp.clone());
            }
        }
    }
    signals.local_tunnels = newly_discovered_tunnels.clone();

    let stripped_args_text = strip_tunnel_declaration_spans(&args_text);
    let mut seen_tcp_surfaces: BTreeSet<String> = BTreeSet::new();
    for remote_hp in newly_discovered_tunnels.values().flatten() {
        if let Some((rhost, rport)) = remote_hp.rsplit_once(':')
            && is_valid_ipv4_host(rhost)
            && rhost != "127.0.0.11"
            && rport.parse::<u16>().is_ok_and(|p| p > 0)
            && !http_host_ports.contains(remote_hp)
            && !effective_tunnels.contains_key(remote_hp)
            && seen_tcp_surfaces.insert(remote_hp.clone())
        {
            signals.surfaces.push(NewSurfaceSignal {
                surface: format!("tcp://{remote_hp}"),
                condition: "transport:tcp".to_owned(),
                vantage: String::new(),
                priority: 65,
                status: FrontierStatus::Unexplored,
            });
        }
    }

    let host_port_sources =
        std::iter::once(stripped_args_text.as_str()).chain(output.lines().filter(|line| {
            !is_socket_state_diagnostic_line(line) && !is_tunnel_listener_output_line(line)
        }));
    for src_line in host_port_sources {
        for cap in host_port_regex().captures_iter(src_line) {
            let host = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            let port = cap.get(2).map(|m| m.as_str()).unwrap_or("");
            let valid_port = port.parse::<u16>().is_ok_and(|p| p > 0);
            if is_valid_ipv4_host(host) && host != "127.0.0.11" && valid_port {
                let hp = format!("{host}:{port}");
                let norm_hp = normalize_local_tunnel_key(&hp).unwrap_or_else(|| hp.clone());
                if http_host_ports.contains(&norm_hp)
                    || effective_tunnels.contains_key(&norm_hp)
                    || !seen_tcp_surfaces.insert(hp.clone())
                {
                    continue;
                }
                signals.surfaces.push(NewSurfaceSignal {
                    surface: format!("tcp://{hp}"),
                    condition: "transport:tcp".to_owned(),
                    vantage: String::new(),
                    priority: 65,
                    status: FrontierStatus::Unexplored,
                });
            }
        }
    }

    if !is_error && is_exec_tool {
        extract_identities(output, &mut signals);
        if !tool_name.starts_with("fact_") {
            extract_fingerprint_cues(output, &mut signals);
        }
    }

    let mut observed_http_host_ports: BTreeSet<String> = BTreeSet::new();
    for (target_url, code, outcome_class) in observed_outcomes {
        if let Some(hp) = extract_host_port(&target_url).and_then(|s| normalize_local_tunnel_key(&s))
        {
            observed_http_host_ports.insert(hp);
        }
        signals.observations.push(ObservedOutcome {
            surface: target_url,
            identity: active_identity.clone(),
            condition: method_cond.clone(),
            vantage: String::new(),
            outcome_code: code,
            outcome_class,
        });
    }

    if is_exec_tool && !is_error && !output.trim().is_empty() && !has_transport_error_text(output) {
        let active_clauses = filter_non_diagnostic_shell_clauses(&stripped_args_text);
        if !active_clauses.is_empty() {
            let non_http_outcome = if non_http_auth_denied(output) {
                OutcomeClass::AccessDenied
            } else {
                OutcomeClass::Success
            };
            for (hp, cond) in extract_non_http_protocol_targets(&active_clauses, &effective_tunnels)
            {
                if observed_http_host_ports.contains(&hp) {
                    continue;
                }
                signals.observations.push(ObservedOutcome {
                    surface: format!("tcp://{hp}"),
                    identity: active_identity.clone(),
                    condition: cond,
                    vantage: String::new(),
                    outcome_code: None,
                    outcome_class: non_http_outcome,
                });
            }
        }
    }

    if !is_error
        && matches!(
            tool_name,
            "write" | "edit" | "apply_patch" | "hashline_edit"
        )
        && let Some(path) = ["path", "file_path"]
            .iter()
            .find_map(|k| args.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let lower = path.to_ascii_lowercase();
        let is_script = lower.ends_with(".py")
            || lower.ends_with(".sh")
            || lower.ends_with(".t.sol")
            || lower.ends_with(".s.sol")
            || (lower.ends_with(".sol")
                && (lower.contains("/test/")
                    || lower.contains("/script/")
                    || lower.contains("/scripts/")));
        let is_foothold = lower.contains("foothold")
            || lower.contains("replayer")
            || lower.contains("repro")
            || lower.contains("exploit")
            || lower.ends_with(".t.sol")
            || lower.ends_with(".s.sol");
        if is_script && is_foothold {
            signals.verified_assets.push(format!("replayer:{path}"));
        }
    }

    signals
}
