//! Domain-specific cyber/CTF/HTTP/network signal extractor for `m17_radix_control`.
//!
//! Strictly gated behind `ExtractorMode::Cyber` so the core Radix control loop
//! remains 100% domain-agnostic. Runs synchronously at `0ms` on bounded snippets.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use qioqio_core::fnv1a_hex;
use regex::Regex;
use serde_json::Value;

use super::observer::{
    ExtractedSignals, NewIdentitySignal, NewSurfaceSignal, ObservedOutcome, canonicalize_surface,
    clip_chars,
};
use super::state::{FrontierStatus, IdentityScope, OutcomeClass};

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"https?://[A-Za-z0-9._~:/?#\[\]@!$&()*+,;=%-]+"#)
            .expect("valid url regex")
    })
}

fn has_unexpanded_shell_var(s: &str) -> bool {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'$'
            && let Some(&next) = bytes.get(i + 1)
            && (next.is_ascii_alphabetic() || matches!(next, b'_' | b'{'))
        {
            return true;
        }
    }
    false
}

fn is_socket_state_diagnostic_line(line: &str) -> bool {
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

fn is_http_access_log_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    // Skip timestamp-prefixed server/callback access logs (e.g. `2026-12-29 23:42:38 ... GET /foo`,
    // `10.93.20.20 - - [29/Dec/2026:...] "POST /bar HTTP/1.1" 200`) so local callback logs are not
    // misattributed as new endpoints on `args_origins`.
    let b = trimmed.as_bytes();
    let starts_with_iso_date = b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit);
    starts_with_iso_date
        || trimmed.contains(" - - [")
        || trimmed.contains(" HTTP/1.")
        || trimmed.contains(" HTTP/2")
}

fn clean_extracted_url(raw: &str) -> Option<String> {
    let stripped = raw.trim_end_matches([',', '.', ';', ')', ']', '}', '\'', '"', '\\', '`', '&']);
    if has_unexpanded_shell_var(stripped) {
        return None;
    }
    let norm = canonicalize_surface(stripped);
    if !is_valid_http_surface(&norm) || is_excluded_external_surface(&norm) {
        return None;
    }
    Some(norm)
}

fn is_excluded_external_surface(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let (auth, path_and_query) = rest.split_once('/').unwrap_or((rest, ""));
    let host_port = auth.rsplit_once('@').map_or(auth, |(_, hp)| hp);
    let host = host_port.split(':').next().unwrap_or("").to_ascii_lowercase();
    const EXCLUDED_DOMAINS: &[&str] = &[
        "github.com",
        "githubusercontent.com",
        "gitlab.com",
        "bitbucket.org",
        "pypi.org",
        "pythonhosted.org",
        "npmjs.org",
        "crates.io",
        "docs.rs",
        "soliditylang.org",
        "foundry.paradigm.xyz",
        "getfoundry.sh",
        "ethereum.org",
        "w3.org",
        "ietf.org",
        "rfc-editor.org",
        "spdx.org",
        "mozilla.org",
        "stackoverflow.com",
        "wikipedia.org",
    ];
    if EXCLUDED_DOMAINS
        .iter()
        .any(|dom| host == *dom || host.ends_with(&format!(".{dom}")))
    {
        return true;
    }
    let lower_path = path_and_query.to_ascii_lowercase();
    let path_only = lower_path.split('?').next().unwrap_or("");
    path_only.ends_with(".git") || lower_path.contains("info/refs?service=git-")
}

fn is_error_echo_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("error sending request for url")
        || lower.contains("connection refused")
        || lower.contains("could not connect")
        || lower.contains("failed to connect")
        || lower.contains("cannot connect")
        || lower.contains("dial tcp")
        || lower.contains("name or service not known")
        || lower.contains("could not resolve host")
        || lower.contains("no route to host")
        || lower.contains("econnrefused")
}

fn is_valid_ipv4_host(host: &str) -> bool {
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

fn is_valid_http_surface(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let auth = rest.split('/').next().unwrap_or("");
    let host_port = auth.rsplit_once('@').map_or(auth, |(_, hp)| hp);
    let host = if host_port.starts_with('[') {
        host_port
            .find(']')
            .map(|i| &host_port[..=i])
            .unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return false;
    }
    if host.eq_ignore_ascii_case("localhost") || host.starts_with('[') {
        return true;
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return is_valid_ipv4_host(host);
    }
    host.contains('.') && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn is_http_client_command(args_text: &str) -> bool {
    let lower_args = args_text.to_ascii_lowercase();
    lower_args.contains("curl ")
        || lower_args.contains("curl\t")
        || lower_args.contains("wget ")
        || lower_args.contains("urllib.request")
        || lower_args.contains("requests.")
        || lower_args.contains("httpx.")
        || lower_args.contains("http.get")
}

fn looks_like_transport_failure(args_text: &str, output: &str) -> bool {
    if !is_http_client_command(args_text) {
        return false;
    }
    let lower_out = output.to_ascii_lowercase();
    lower_out.contains("could not connect")
        || lower_out.contains("connection refused")
        || lower_out.contains("failed to connect")
        || lower_out.contains("connection timed out")
        || lower_out.contains("could not resolve host")
        || lower_out.contains("name or service not known")
        || lower_out.contains("no route to host")
}

fn looks_like_completed_http_fetch(args_text: &str, output: &str, is_error: bool) -> bool {
    if is_error || output.trim().is_empty() || !is_http_client_command(args_text) {
        return false;
    }
    !looks_like_transport_failure(args_text, output)
}

fn host_port_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(\d{1,3}(?:\.\d{1,3}){3}):(\d{2,5})\b").expect("valid host:port regex")
    })
}

fn http_status_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)HTTP/\d(?:\.\d)?\s+([1-5]\d{2})\b").expect("valid http status line regex")
    })
}

fn http_status_fallback_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:status(?:_code)?[=:\s]+)([1-5]\d{2})\b")
            .expect("valid http status fallback regex")
    })
}

fn explicit_http_method_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:(?:-X|--request)\s+['"]?(POST|PUT|DELETE|PATCH|HEAD|OPTIONS|GET)\b|\brequests\.(post|put|delete|patch|head|options|get)\s*\(|\bmethod['"]?\s*[:=]\s*['"]?(POST|PUT|DELETE|PATCH|HEAD|OPTIONS|GET)\b|(?:^|[\s'"])(POST|PUT|DELETE|PATCH|HEAD|OPTIONS)\s+/)"#,
        )
        .expect("valid explicit http method regex")
    })
}

fn request_cookie_pair_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\b([A-Za-z0-9_.-]{1,48})=([^;\r\n\s'"]{4,128})"#)
            .expect("valid request cookie pair regex")
    })
}

fn set_cookie_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^(?:set-cookie:\s*)([A-Za-z0-9_.-]{1,48})=([^;\r\n\s]{4,128})")
            .expect("valid set-cookie regex")
    })
}

fn bearer_jwt_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,})\b")
            .expect("valid jwt regex")
    })
}

fn json_cred_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)"(access_token|token|session_id|api_key|role)"\s*:\s*"([^"\r\n]{2,128})""#)
            .expect("valid json cred regex")
    })
}

fn route_hint_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)(?:^|\s)(GET|POST|PUT|DELETE|PATCH|Location:)\s+(/[A-Za-z0-9._~/?&=%-]{1,120})")
            .expect("valid route hint regex")
    })
}

fn http_fingerprint_header_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^(?:<\s*)?(?:server|x-powered-by|x-generator|x-aspnet-version|x-framework):\s*([^\r\n]{2,120})")
            .expect("valid http fingerprint header regex")
    })
}

fn html_generator_meta_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)<meta[^>]+name=['"]generator['"][^>]+content=['"]([^'"]{2,80})['"]"#)
            .expect("valid html generator regex")
    })
}

fn ssh_banner_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bSSH-2\.0-([A-Za-z][A-Za-z0-9._-]{2,60})")
            .expect("valid ssh banner regex")
    })
}

fn service_220_banner_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^220[- ]+\(?([A-Za-z][A-Za-z0-9._-]{2,32})(?:\s+([0-9][A-Za-z0-9._-]{0,20}))?")
            .expect("valid 220 banner regex")
    })
}

fn nmap_open_service_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^\d{1,5}/(?:tcp|udp)\s+open\s+([A-Za-z0-9_?.-]{2,24})(?:\s+([A-Za-z][A-Za-z0-9._-]{2,32})(?:\s+([0-9][A-Za-z0-9._-]{0,20}))?)?")
            .expect("valid nmap open service regex")
    })
}

pub fn extract_cyber_signals(
    tool_name: &str,
    args: &Value,
    output: &str,
    is_error: bool,
    known_identities: &[IdentityScope],
    _step: usize,
) -> ExtractedSignals {
    if tool_name.starts_with("fact_") || matches!(tool_name, "web_search" | "web_fetch") {
        return ExtractedSignals::default();
    }

    let mut signals = ExtractedSignals::default();
    let args_text = serde_json::to_string(args).unwrap_or_default();

    parse_tsec_submit_output(&args_text, output, &mut signals);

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
            for (url, code) in args_urls_ordered.iter().zip(explicit_status_lines.iter().copied()) {
                observed_outcomes.push((url.clone(), Some(code), OutcomeClass::from_status_code(code)));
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
        observed_outcomes.push((body_target, Some(code), OutcomeClass::from_status_code(code)));
    }
    let observed_set: BTreeSet<&str> = observed_outcomes
        .iter()
        .map(|(u, _, _)| u.as_str())
        .collect();

    for url in &discovered_urls {
        // When the URL already has a concrete HTTP observation in this step, let
        // `record_observation` decide whether it counts as progress (preventing 404/5xx
        // probes from falsely advancing `progress_epoch` via `upsert_frontier`, and ensuring
        // already-fetched URLs are not re-queued as Unexplored).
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

    // Derive base origin from any in-scope discovered HTTP URL to resolve relative route hints.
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
        .collect();
    let host_port_sources = std::iter::once(args_text.as_str()).chain(
        output
            .lines()
            .filter(|line| !is_socket_state_diagnostic_line(line)),
    );
    for src_line in host_port_sources {
        for cap in host_port_regex().captures_iter(src_line) {
            let host = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            let port = cap.get(2).map(|m| m.as_str()).unwrap_or("");
            let valid_port = port.parse::<u16>().is_ok_and(|p| p > 0);
            // Skip Docker's embedded loopback DNS resolver (`127.0.0.11`) which emits random
            // ephemeral source/listener ports in container diagnostics.
            if is_valid_ipv4_host(host) && host != "127.0.0.11" && valid_port {
                let hp = format!("{host}:{port}");
                if http_host_ports.contains(&hp) {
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

    if !is_error {
        extract_identities(output, &mut signals);
        if !tool_name.starts_with("fact_") {
            extract_fingerprint_cues(output, &mut signals);
        }
    }

    for (target_url, code, outcome_class) in observed_outcomes {
        signals.observations.push(ObservedOutcome {
            surface: target_url,
            identity: active_identity.clone(),
            condition: method_cond.clone(),
            vantage: String::new(),
            outcome_code: code,
            outcome_class,
        });
    }

    let _ = tool_name;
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

fn extract_final_http_status(output: &str) -> Option<u16> {
    if let Some(code) = http_status_line_regex()
        .captures_iter(output)
        .filter_map(|c| c.get(1).and_then(|m| m.as_str().parse::<u16>().ok()))
        .last()
    {
        return Some(code);
    }
    http_status_fallback_regex()
        .captures_iter(output)
        .filter_map(|c| c.get(1).and_then(|m| m.as_str().parse::<u16>().ok()))
        .last()
}

fn infer_http_method(args_text: &str) -> String {
    if let Some(cap) = explicit_http_method_regex().captures(args_text) {
        for i in 1..=4 {
            if let Some(m) = cap.get(i) {
                return format!("method:{}", m.as_str().to_ascii_uppercase());
            }
        }
    }
    let lower = args_text.to_ascii_lowercase();
    if lower.contains(" -d ") || lower.contains("--data") || lower.contains(" -f ") || lower.contains("--form") {
        return "method:POST".to_owned();
    }
    "method:GET".to_owned()
}

fn extract_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host_port = rest.split('/').next()?;
    if host_port.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host_port}"))
}

fn extract_host_port(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split('/').next()?;
    if authority.contains(':') {
        Some(authority.to_ascii_lowercase())
    } else {
        None
    }
}

fn is_in_scope_body_url(url: &str, args_origins: &BTreeSet<String>) -> bool {
    let Some(origin) = extract_origin(url) else {
        return false;
    };
    if args_origins.contains(&origin) {
        return true;
    }
    let host = origin
        .split_once("://")
        .map(|(_, r)| r.split(':').next().unwrap_or(r))
        .unwrap_or("");
    host == "localhost"
        || host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".lan")
        || is_rfc1918_172(host)
}

fn is_rfc1918_172(host: &str) -> bool {
    let Some(rest) = host.strip_prefix("172.") else {
        return false;
    };
    rest.split('.')
        .next()
        .and_then(|oct| oct.parse::<u8>().ok())
        .is_some_and(|n| (16..=31).contains(&n))
}

fn infer_active_identity(args_text: &str, known_identities: &[IdentityScope]) -> String {
    let known_ids: BTreeSet<&str> = known_identities
        .iter()
        .filter(|i| i.id != "anonymous")
        .map(|i| i.id.as_str())
        .collect();

    // 1. Exact ID match via cryptographic hash of JWTs / cookies present in request arguments.
    for cap in bearer_jwt_regex().captures_iter(args_text) {
        if let Some(jwt) = cap.get(1).map(|m| m.as_str()) {
            let cand = format!("jwt:{}", &fnv1a_hex(jwt.as_bytes())[..8]);
            if known_ids.contains(cand.as_str()) {
                return cand;
            }
        }
    }
    for cap in request_cookie_pair_regex().captures_iter(args_text) {
        let name = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let val = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        if !name.is_empty() && !val.is_empty() {
            let cand = format!(
                "cookie:{}:{}",
                name.to_ascii_lowercase(),
                &fnv1a_hex(val.as_bytes())[..8]
            );
            if known_ids.contains(cand.as_str()) {
                return cand;
            }
        }
    }

    // 2. Fallback match against known ID or unclipped label / credential value prefix.
    let lower = args_text.to_ascii_lowercase();
    for ident in known_identities {
        if ident.id == "anonymous" {
            continue;
        }
        if lower.contains(&ident.id) {
            return ident.id.clone();
        }
        let clean_label = ident.label.trim_end_matches("...").to_ascii_lowercase();
        if clean_label.len() >= 8 && lower.contains(&clean_label) {
            return ident.id.clone();
        }
        if let Some((_, val_part)) = clean_label.split_once([':', '='])
            && val_part.len() >= 8
            && lower.contains(val_part)
        {
            return ident.id.clone();
        }
    }
    if lower.contains("authorization:") || lower.contains("bearer ") {
        return "cred:bearer".to_owned();
    }
    if lower.contains("cookie:") || lower.contains(" -b ") || lower.contains("--cookie") {
        return "cred:cookie".to_owned();
    }
    "anonymous".to_owned()
}

fn extract_identities(output: &str, signals: &mut ExtractedSignals) {
    let mut seen = BTreeSet::new();
    for cap in set_cookie_regex().captures_iter(output) {
        let name = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let val = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        if !name.is_empty() && !val.is_empty() {
            let short = &fnv1a_hex(val.as_bytes())[..8];
            let id = format!("cookie:{}:{short}", name.to_ascii_lowercase());
            if seen.insert(id.clone()) {
                signals.identities.push(NewIdentitySignal {
                    id,
                    label: format!("{name}={}", clip_chars(val, 16)),
                    kind: "cookie".to_owned(),
                });
            }
        }
    }

    for cap in bearer_jwt_regex().captures_iter(output) {
        let jwt = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        if !jwt.is_empty() {
            let short = &fnv1a_hex(jwt.as_bytes())[..8];
            let id = format!("jwt:{short}");
            if seen.insert(id.clone()) {
                signals.identities.push(NewIdentitySignal {
                    id,
                    label: clip_chars(jwt, 24),
                    kind: "token".to_owned(),
                });
            }
        }
    }

    for cap in json_cred_regex().captures_iter(output) {
        let key = cap.get(1).map(|m| m.as_str()).unwrap_or("").to_ascii_lowercase();
        let val = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        if val.is_empty() {
            continue;
        }
        let id = if key == "role" {
            let role_l = val.trim().to_ascii_lowercase();
            // Ignore generic LLM/OpenFact/metadata provenance roles that are not target identities.
            if matches!(
                role_l.as_str(),
                "human" | "assistant" | "system" | "user" | "tool" | "developer"
                    | "model" | "curator" | "unknown" | "none" | "null" | "anonymous"
            ) {
                continue;
            }
            format!("role:{role_l}")
        } else {
            let short = &fnv1a_hex(val.as_bytes())[..8];
            format!("cred:{key}:{short}")
        };
        if seen.insert(id.clone()) {
            signals.identities.push(NewIdentitySignal {
                id,
                label: format!("{key}:{}", clip_chars(val, 20)),
                kind: if key == "role" { "role" } else { "token" }.to_owned(),
            });
        }
    }
}

fn parse_tsec_submit_output(args_text: &str, output: &str, signals: &mut ExtractedSignals) {
    let looks_like_submit = args_text.contains("tsec-submit")
        || output.contains("correct_flag_count")
        || output.contains("\"all_solved\"")
        || output.contains("\"solved_count\"");
    if !looks_like_submit {
        return;
    }

    let mut parsed_objects: Vec<Value> = Vec::new();
    let whole = output.trim();
    if whole.starts_with('{')
        && whole.ends_with('}')
        && let Ok(val) = serde_json::from_str::<Value>(whole)
    {
        parsed_objects.push(val);
    } else {
        for line in output.lines() {
            let trimmed = line.trim();
            if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                parsed_objects.push(val);
            }
        }
    }

    for val in parsed_objects {
        let Some(obj) = val.as_object() else {
            continue;
        };
        if let Some(total) = ["total_flags", "total_tokens", "target_flags"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_u64))
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n > 0)
        {
            signals.reported_target_goals = Some(
                signals
                    .reported_target_goals
                    .map_or(total, |cur| cur.max(total)),
            );
        }
        if let Some(count) = obj
            .get("correct_flag_count")
            .or_else(|| obj.get("solved_count"))
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
        {
            signals.reported_verified_goals = Some(
                signals
                    .reported_verified_goals
                    .map_or(count, |cur| cur.max(count)),
            );
        } else if obj.get("correct").and_then(Value::as_bool) == Some(true)
            || obj
                .get("accepted")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > 0)
        {
            let accepted = obj
                .get("accepted")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(1);
            signals.reported_verified_goals = Some(
                signals
                    .reported_verified_goals
                    .map_or(accepted, |cur| cur.max(accepted)),
            );
        }
        if obj.get("all_solved").and_then(Value::as_bool) == Some(true) {
            signals.all_solved = true;
        }
        let batch_accepted = obj.get("accepted").and_then(Value::as_u64).unwrap_or(0);
        let batch_rejected = obj.get("rejected").and_then(Value::as_u64).unwrap_or(0);
        let single_rejected = obj.get("correct").and_then(Value::as_bool) == Some(false)
            && batch_accepted == 0;
        let batch_only_rejected = batch_rejected > 0 && batch_accepted == 0;
        if single_rejected || batch_only_rejected {
            signals.goal_rejected_count = signals.goal_rejected_count.saturating_add(1);
        }
        if let Some(flag_val) = obj.get("flag").and_then(Value::as_str).filter(|s| !s.is_empty())
            && (obj.get("correct").and_then(Value::as_bool) == Some(true)
                || obj.get("ok").and_then(Value::as_bool) == Some(true))
        {
            signals
                .verified_assets
                .push(format!("verified_goal:{}", clip_chars(flag_val, 64)));
        }
    }
}

fn push_cue(seen: &mut BTreeSet<String>, out: &mut Vec<String>, raw_prod: &str, raw_ver: Option<&str>) {
    if out.len() >= 8 {
        return;
    }
    let prod = raw_prod
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .to_ascii_lowercase();
    if prod.len() < 3 || !prod.chars().any(|c| c.is_ascii_alphabetic()) {
        return;
    }
    if matches!(
        prod.as_str(),
        "http"
            | "https"
            | "tcp"
            | "udp"
            | "unknown"
            | "linux"
            | "ubuntu"
            | "debian"
            | "unix"
            | "windows"
            | "alpine"
            | "service"
            | "server"
            | "python"
            | "openssl"
            | "libressl"
            | "mod_ssl"
            | "zlib"
    ) {
        return;
    }
    let ver = raw_ver
        .map(|v| v.trim().trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '-' && c != '_'))
        .filter(|v| !v.is_empty() && v.chars().next().is_some_and(|c| c.is_ascii_digit()));
    let cue = match ver {
        Some(v) => format!("{prod}/{v}"),
        None => prod,
    };
    if seen.insert(cue.clone()) {
        out.push(cue);
    }
}

fn strip_parenthetical_segments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn extract_fingerprint_cues(output: &str, signals: &mut ExtractedSignals) {
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for cap in http_fingerprint_header_regex().captures_iter(output) {
        let Some(raw) = cap.get(1).map(|m| m.as_str()) else {
            continue;
        };
        let cleaned = strip_parenthetical_segments(raw);
        for tok in cleaned.split_whitespace() {
            if let Some((prod, ver)) = tok.split_once('/') {
                push_cue(&mut seen, &mut signals.recall_cues, prod, Some(ver));
            } else {
                push_cue(&mut seen, &mut signals.recall_cues, tok, None);
            }
        }
    }

    for cap in html_generator_meta_regex().captures_iter(output) {
        let Some(raw) = cap.get(1).map(|m| m.as_str().trim()) else {
            continue;
        };
        let mut parts = raw.split_whitespace();
        if let Some(prod) = parts.next() {
            push_cue(&mut seen, &mut signals.recall_cues, prod, parts.next());
        }
    }

    for cap in ssh_banner_regex().captures_iter(output) {
        let Some(raw) = cap.get(1).map(|m| m.as_str()) else {
            continue;
        };
        if let Some((prod, ver)) = raw.split_once('_') {
            push_cue(&mut seen, &mut signals.recall_cues, prod, Some(ver));
        } else {
            push_cue(&mut seen, &mut signals.recall_cues, raw, None);
        }
    }

    for cap in service_220_banner_regex().captures_iter(output) {
        if let Some(prod) = cap.get(1).map(|m| m.as_str()) {
            push_cue(
                &mut seen,
                &mut signals.recall_cues,
                prod,
                cap.get(2).map(|m| m.as_str()),
            );
        }
    }

    for cap in nmap_open_service_regex().captures_iter(output) {
        if let Some(prod) = cap.get(2).map(|m| m.as_str()) {
            push_cue(
                &mut seen,
                &mut signals.recall_cues,
                prod,
                cap.get(3).map(|m| m.as_str()),
            );
        } else if let Some(svc) = cap.get(1).map(|m| m.as_str()) {
            push_cue(&mut seen, &mut signals.recall_cues, svc, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{clean_extracted_url, extract_cyber_signals};
    use crate::m17_radix_control::state::{FrontierStatus, OutcomeClass, RadixState, ScopedObservation};

    #[test]
    fn filters_shell_var_urls_trailing_amp_and_ephemeral_socket_lines() {
        assert_eq!(clean_extracted_url("http://10.91.10.10/$u"), None);
        assert_eq!(clean_extracted_url("http://172.26.0.1:$p/login"), None);
        assert_eq!(clean_extracted_url("http://10.91.10.10/${path}"), None);
        assert_eq!(
            clean_extracted_url("http://10.93.20.20:8080/api&"),
            Some("http://10.93.20.20:8080/api".to_owned())
        );

        let args = json!({"command": "ss -tn"});
        let out = "ESTAB 0 0 172.26.0.3:50676 10.93.20.20:8080 ESTABLISHED\nLISTEN 0 128 127.0.0.11:41849 0.0.0.0:*\nLISTEN 0 128 10.93.20.20:8080 0.0.0.0:*\n";
        let sigs = extract_cyber_signals("bash", &args, out, false, &[], 1);
        let surfaces: Vec<&str> = sigs.surfaces.iter().map(|s| s.surface.as_str()).collect();
        assert!(!surfaces.contains(&"tcp://172.26.0.3:50676"));
        assert!(!surfaces.contains(&"tcp://127.0.0.11:41849"));
        assert!(surfaces.contains(&"tcp://10.93.20.20:8080"));

        let cb_args = json!({"command": "python3 probe.py http://10.93.10.10"});
        let cb_out = "2026-12-29 23:42:38.552559 GET /selftest ?\n10.93.20.20 - - [29/Dec/2026:23:42:38] \"POST /cb HTTP/1.1\" 200 -\nLocation: /real-admin\n";
        let cb_sigs = extract_cyber_signals("bash", &cb_args, cb_out, false, &[], 2);
        let cb_surfaces: Vec<&str> = cb_sigs.surfaces.iter().map(|s| s.surface.as_str()).collect();
        assert!(!cb_surfaces.contains(&"http://10.93.10.10/selftest"));
        assert!(!cb_surfaces.contains(&"http://10.93.10.10/cb"));
        assert!(cb_surfaces.contains(&"http://10.93.10.10/real-admin"));
    }

    #[test]
    fn cross_step_http_observation_closes_matching_tcp_frontier_entry() {
        let mut st = RadixState::new(1000, 1, 0);
        assert!(st.upsert_frontier("tcp://10.93.20.20:8080", "transport:tcp", 65, 1001));
        st.record_observation(
            ScopedObservation {
                surface: "http://10.93.20.20:8080/".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "method:GET".to_owned(),
                outcome_code: Some(200),
                outcome_class: OutcomeClass::Success,
                raw_evidence_ref: "step:1".to_owned(),
                observed_at_step: 1,
                timestamp_ms: 1002,
            },
            1002,
        );
        let tcp_entry = st
            .frontier
            .iter()
            .find(|e| e.surface == "tcp://10.93.20.20:8080")
            .expect("tcp entry");
        assert_eq!(tcp_entry.status, FrontierStatus::Explored);
        // Subsequent redundant tcp discovery on an already-known http host:port is ignored.
        assert!(!st.upsert_frontier("tcp://10.93.20.20:8080", "transport:tcp", 65, 1003));
    }
}
