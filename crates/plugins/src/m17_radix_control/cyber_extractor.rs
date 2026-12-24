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
use super::state::{IdentityScope, OutcomeClass};

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"https?://[A-Za-z0-9._~:/?#\[\]@!$&'()*+,;=%-]+"#)
            .expect("valid url regex")
    })
}

fn host_port_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(\d{1,3}(?:\.\d{1,3}){3}):(\d{2,5})\b").expect("valid host:port regex")
    })
}

fn http_status_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:HTTP/\d(?:\.\d)?\s+|status[=:\s]+|\[)([1-5]\d{2})(?:\b|\])")
            .expect("valid http status regex")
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

pub fn extract_cyber_signals(
    tool_name: &str,
    args: &Value,
    output: &str,
    is_error: bool,
    known_identities: &[IdentityScope],
    _step: usize,
) -> ExtractedSignals {
    let mut signals = ExtractedSignals::default();
    let args_text = serde_json::to_string(args).unwrap_or_default();

    parse_tsec_submit_output(&args_text, output, &mut signals);

    let mut discovered_urls: BTreeSet<String> = BTreeSet::new();
    for m in url_regex().find_iter(&args_text) {
        let norm = canonicalize_surface(m.as_str().trim_end_matches([',', '.', ';', ')']));
        if !norm.is_empty() {
            discovered_urls.insert(norm);
        }
    }
    for m in url_regex().find_iter(output) {
        let norm = canonicalize_surface(m.as_str().trim_end_matches([',', '.', ';', ')']));
        if !norm.is_empty() {
            discovered_urls.insert(norm);
        }
    }

    let method_cond = infer_http_method(&args_text);
    for url in &discovered_urls {
        signals.surfaces.push(NewSurfaceSignal {
            surface: url.clone(),
            condition: method_cond.clone(),
            priority: 80,
        });
    }

    // Derive base origin from any discovered HTTP URL to resolve relative route hints.
    if let Some(base_origin) = discovered_urls.iter().find_map(|u| extract_origin(u)) {
        for cap in route_hint_regex().captures_iter(output) {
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
                    priority: 78,
                });
            }
        }
    }

    for cap in host_port_regex().captures_iter(&args_text).chain(host_port_regex().captures_iter(output)) {
        let host = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let port = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        if !host.is_empty() && !port.is_empty() {
            let surface = format!("tcp://{host}:{port}");
            signals.surfaces.push(NewSurfaceSignal {
                surface,
                condition: "transport:tcp".to_owned(),
                priority: 75,
            });
        }
    }

    if !is_error {
        extract_identities(output, &mut signals);
    }

    let active_identity = infer_active_identity(&args_text, known_identities);
    if let Some(target_url) = url_regex()
        .find(&args_text)
        .map(|m| canonicalize_surface(m.as_str().trim_end_matches([',', '.', ';', ')'])))
        .or_else(|| discovered_urls.iter().next().cloned())
        && !target_url.is_empty()
    {
        for cap in http_status_regex().captures_iter(output) {
            if let Some(code) = cap
                .get(1)
                .and_then(|m| m.as_str().parse::<u16>().ok())
            {
                signals.observations.push(ObservedOutcome {
                    surface: target_url.clone(),
                    identity: active_identity.clone(),
                    condition: method_cond.clone(),
                    outcome_code: Some(code),
                    outcome_class: OutcomeClass::from_status_code(code),
                });
                break;
            }
        }
    }

    let _ = tool_name;
    signals
}

fn infer_http_method(args_text: &str) -> String {
    let upper = args_text.to_ascii_uppercase();
    for m in ["POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"] {
        if upper.contains(m) {
            return format!("method:{m}");
        }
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

fn infer_active_identity(args_text: &str, known_identities: &[IdentityScope]) -> String {
    let lower = args_text.to_ascii_lowercase();
    for ident in known_identities {
        if ident.id == "anonymous" {
            continue;
        }
        if lower.contains(&ident.id)
            || (!ident.label.is_empty() && lower.contains(&ident.label.to_ascii_lowercase()))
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
            format!("role:{}", val.to_ascii_lowercase())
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
        || output.contains("\"all_solved\"");
    if !looks_like_submit {
        return;
    }

    for line in output.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        if let Some(count) = obj
            .get("correct_flag_count")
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
