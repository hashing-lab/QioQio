//! Protocol-level local port-forward / proxy alias detection and non-HTTP URI extraction.
//!
//! Covers durable transport syntaxes (`ssh -L/-D`, `--socks4/5`, `*_proxy`, `socat`,
//! `LISTEN ... "ssh"|"socat"`, standard `scheme://host:port` URIs, and active access to
//! remembered local tunnel ports) without hardcoding third-party offensive CLI whitelists.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;

use super::super::endpoint_map::{normalize_local_tunnel_key, normalize_remote_tunnel_target};

pub(super) fn is_socket_state_diagnostic_line(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    upper.contains("ESTABLISHED")
        || upper.contains("TIME-WAIT")
        || upper.contains("TIME_WAIT")
        || upper.contains("CLOSE-WAIT")
        || upper.contains("CLOSE_WAIT")
        || upper.contains("FIN-WAIT")
        || upper.contains("FIN_WAIT")
        || upper.contains("SYN-SENT")
        || upper.contains("SYN_SENT")
        || upper.contains("SYN-RECV")
        || upper.contains("SYN_RECV")
        || upper.contains("LAST-ACK")
}

pub(super) fn is_valid_ipv4_host(host: &str) -> bool {
    let mut octets = host.split('.');
    let mut count = 0usize;
    for (idx, part) in octets.by_ref().enumerate() {
        let Ok(val) = part.parse::<u8>() else {
            return false;
        };
        if idx == 0 && val == 0 {
            return false;
        }
        count += 1;
    }
    count == 4
}

pub(super) fn has_transport_error_text(output: &str) -> bool {
    let lower_out = output.to_ascii_lowercase();
    lower_out.contains("could not connect")
        || lower_out.contains("connection refused")
        || lower_out.contains("failed to connect")
        || lower_out.contains("connection timed out")
        || lower_out.contains("operation timed out")
        || lower_out.contains("could not resolve host")
        || lower_out.contains("name or service not known")
        || lower_out.contains("no route to host")
        || lower_out.contains("network is unreachable")
        || lower_out.contains("econnrefused")
        || lower_out.contains("can't contact ldap server")
        || lower_out.contains("connection reset by peer")
}

pub(super) fn host_port_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(\d{1,3}(?:\.\d{1,3}){3}):(\d{2,5})\b").expect("valid host:port regex")
    })
}

fn ssh_local_forward_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?:^|[\s'"\\])-L\s*(?:\\?['"])?(?:(\d{1,3}(?:\.\d{1,3}){3}|localhost):)?(\d{2,5}):([A-Za-z0-9._-]+):(\d{1,5})\b"#,
        )
        .expect("valid ssh -L regex")
    })
}

fn ssh_dynamic_forward_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?:^|[\s'"\\])-D\s*(?:\\?['"])?(?:(\d{1,3}(?:\.\d{1,3}){3}|localhost):)?(\d{2,5})\b"#,
        )
        .expect("valid ssh -D regex")
    })
}

fn proxy_endpoint_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:--socks[45](?:h|-hostname)?\s+|socks[45]h?://|(?:https?|all)_proxy=\\?['"]?https?://|\bsocks[45]\s+)(\d{1,3}(?:\.\d{1,3}){3}|localhost)[:\s](\d{2,5})\b"#,
        )
        .expect("valid proxy endpoint regex")
    })
}

fn socat_forward_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\bTCP4?-LISTEN:(\d{2,5})\b[^\n;]*?\bTCP4?:([A-Za-z0-9._-]+):(\d{1,5})\b",
        )
        .expect("valid socat forward regex")
    })
}

fn record_tunnel_entry(
    out: &mut BTreeMap<String, Option<String>>,
    raw_local: &str,
    raw_remote: Option<&str>,
) {
    let Some(local_key) = normalize_local_tunnel_key(raw_local) else {
        return;
    };
    let remote = raw_remote.and_then(normalize_remote_tunnel_target);
    match out.get_mut(&local_key) {
        Some(existing) => {
            if remote.is_some() {
                *existing = remote;
            }
        }
        None => {
            out.insert(local_key, remote);
        }
    }
}

pub(super) fn is_tunnel_listener_output_line(line: &str) -> bool {
    line.contains("LISTEN")
        && (line.contains("127.0.0.1:") || line.contains("localhost:"))
        && (line.contains("\"ssh\"") || line.contains("\"socat\""))
}

pub(super) fn extract_local_tunnels(
    args_text: &str,
    output: &str,
) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    for cap in ssh_local_forward_regex().captures_iter(args_text) {
        let lhost = cap.get(1).map(|m| m.as_str()).unwrap_or("127.0.0.1");
        let lport = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let rhost = cap.get(3).map(|m| m.as_str()).unwrap_or("");
        let rport = cap.get(4).map(|m| m.as_str()).unwrap_or("");
        if !lport.is_empty() && !rhost.is_empty() && !rport.is_empty() {
            record_tunnel_entry(
                &mut out,
                &format!("{lhost}:{lport}"),
                Some(&format!("{rhost}:{rport}")),
            );
        }
    }
    for cap in ssh_dynamic_forward_regex().captures_iter(args_text) {
        let lhost = cap.get(1).map(|m| m.as_str()).unwrap_or("127.0.0.1");
        if let Some(lport) = cap.get(2).map(|m| m.as_str()) {
            record_tunnel_entry(&mut out, &format!("{lhost}:{lport}"), None);
        }
    }
    for cap in proxy_endpoint_regex().captures_iter(args_text) {
        if let (Some(h), Some(p)) = (cap.get(1), cap.get(2)) {
            record_tunnel_entry(&mut out, &format!("{}:{}", h.as_str(), p.as_str()), None);
        }
    }
    for cap in socat_forward_regex().captures_iter(args_text) {
        if let (Some(lp), Some(rh), Some(rp)) = (cap.get(1), cap.get(2), cap.get(3)) {
            record_tunnel_entry(
                &mut out,
                &format!("127.0.0.1:{}", lp.as_str()),
                Some(&format!("{}:{}", rh.as_str(), rp.as_str())),
            );
        }
    }
    for line in output.lines().filter(|l| is_tunnel_listener_output_line(l)) {
        for cap in host_port_regex().captures_iter(line) {
            if let (Some(h), Some(p)) = (cap.get(1), cap.get(2))
                && h.as_str().starts_with("127.")
            {
                record_tunnel_entry(&mut out, &format!("{}:{}", h.as_str(), p.as_str()), None);
            }
        }
    }
    out
}

pub(super) fn strip_tunnel_declaration_spans(args_text: &str) -> String {
    let s1 = ssh_local_forward_regex().replace_all(args_text, " ");
    let s2 = ssh_dynamic_forward_regex().replace_all(&s1, " ");
    let s3 = proxy_endpoint_regex().replace_all(&s2, " ");
    socat_forward_regex().replace_all(&s3, " ").into_owned()
}

fn clause_is_local_diagnostic(raw_clause: &str) -> bool {
    let trimmed = raw_clause
        .trim()
        .trim_start_matches(['{', '"', '\'', ' '])
        .trim_start_matches("command")
        .trim_start_matches(['"', ':', ' ', '\'']);
    if trimmed.is_empty() {
        return true;
    }
    let mut words = trimmed.split_whitespace().peekable();
    while let Some(&w) = words.peek() {
        if w.contains('=') && !w.starts_with('-') {
            words.next();
            continue;
        }
        if w == "env" {
            words.next();
            continue;
        }
        if w == "timeout" {
            words.next();
            let _ = words.next();
            continue;
        }
        break;
    }
    let Some(head) = words.next() else {
        return true;
    };
    let bin = head
        .trim_matches(['"', '\'', '`'])
        .rsplit('/')
        .next()
        .unwrap_or(head)
        .to_ascii_lowercase();
    matches!(
        bin.as_str(),
        "ss" | "netstat"
            | "lsof"
            | "ps"
            | "pgrep"
            | "pkill"
            | "kill"
            | "cat"
            | "echo"
            | "grep"
            | "rg"
            | "head"
            | "tail"
            | "ls"
            | "sed"
            | "awk"
    )
}

pub(super) fn filter_non_diagnostic_shell_clauses(cmd_text: &str) -> String {
    let mut kept = Vec::new();
    for seg in cmd_text.split([';', '|', '\n']) {
        for clause in seg.split("&&") {
            if !clause_is_local_diagnostic(clause) {
                kept.push(clause.trim());
            }
        }
    }
    kept.join(" && ")
}

fn non_http_uri_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(ldaps?|smb|ssh|rdp|ftp|postgres(?:ql)?|mysql|redis|winrm|mssql)://(?:[^/\s'@]+@)?([A-Za-z0-9._-]+)(?::(\d{1,5}))?\b",
        )
        .expect("valid non-http uri regex")
    })
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "ldap" => Some(389),
        "ldaps" => Some(636),
        "smb" => Some(445),
        "ssh" => Some(22),
        "rdp" => Some(3389),
        "ftp" => Some(21),
        "postgres" | "postgresql" => Some(5432),
        "mysql" => Some(3306),
        "redis" => Some(6379),
        "winrm" => Some(5985),
        "mssql" => Some(1433),
        _ => None,
    }
}

pub(super) fn non_http_auth_denied(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("logon_failure")
        || lower.contains("access_denied")
        || lower.contains("invalid credentials")
        || lower.contains("permission denied (publickey")
        || lower.contains("authentication failed")
}

fn args_references_local_port(client_args: &str, lport: &str) -> bool {
    let lower = client_args.to_ascii_lowercase();
    let mentions_loopback = lower.contains("127.0.0.1") || lower.contains("localhost");
    if !mentions_loopback {
        return false;
    }
    let patterns = [
        format!("127.0.0.1:{lport}"),
        format!("localhost:{lport}"),
        format!("127.0.0.1 {lport}"),
        format!("localhost {lport}"),
        format!("-p {lport}"),
        format!("-p{lport}"),
        format!("--port {lport}"),
        format!("--port={lport}"),
        format!("port={lport}"),
        format!("port: {lport}"),
        format!(", {lport})"),
        format!(",{lport})"),
    ];
    patterns.iter().any(|pat| {
        lower.match_indices(pat).any(|(idx, _)| {
            let end = idx + pat.len();
            lower
                .as_bytes()
                .get(end)
                .is_none_or(|b| !b.is_ascii_digit())
        })
    })
}

pub(super) fn extract_non_http_protocol_targets(
    client_args: &str,
    effective_tunnels: &BTreeMap<String, Option<String>>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    // 1. Standard non-HTTP URI schemes (`ldap://`, `smb://`, `ssh://`, `postgres://`, etc.).
    for cap in non_http_uri_regex().captures_iter(client_args) {
        let scheme = cap
            .get(1)
            .map(|m| m.as_str().to_ascii_lowercase())
            .unwrap_or_default();
        let host = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let port = cap
            .get(3)
            .and_then(|m| m.as_str().parse::<u16>().ok())
            .filter(|&p| p > 0)
            .or_else(|| default_port_for_scheme(&scheme));
        if let Some(p) = port
            && let Some(hp) = normalize_local_tunnel_key(&format!("{host}:{p}"))
            && seen.insert(hp.clone())
        {
            out.push((hp, format!("transport:{scheme}")));
        }
    }

    // 2. Active client access to any known `-L` local tunnel endpoint.
    for (local_hp, remote_opt) in effective_tunnels {
        if remote_opt.is_none() {
            continue;
        }
        if let Some((_, lport)) = local_hp.rsplit_once(':')
            && args_references_local_port(client_args, lport)
            && seen.insert(local_hp.clone())
        {
            out.push((local_hp.clone(), "transport:tcp".to_owned()));
        }
    }

    out
}
