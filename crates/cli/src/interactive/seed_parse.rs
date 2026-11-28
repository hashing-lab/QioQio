use std::path::Path;

use serde_json::Value;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::seed::{ParsedSeed, SeedAccumulator, SeedSourceKind};

struct ParsedHttpUrl {
    origin: String,
    path: String,
    query_keys: Vec<String>,
    url_secrets: Vec<String>,
}

fn is_sensitive_query_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "auth"
            | "auth_token"
            | "api_key"
            | "apikey"
            | "key"
            | "secret"
            | "client_secret"
            | "password"
            | "passwd"
            | "pass"
            | "session"
            | "session_id"
            | "sid"
            | "csrf"
            | "csrf_token"
            | "xsrf"
            | "xsrf_token"
            | "jwt"
            | "bearer"
            | "signature"
            | "sig"
            | "credential"
            | "private_key"
    )
}

fn sanitize_url_for_error(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    if let Some((scheme, rest)) = without_query.split_once("://") {
        let rest_clean = if let Some((_, after_at)) = rest.rsplit_once('@') {
            after_at
        } else {
            rest
        };
        format!("{scheme}://{rest_clean}")
    } else if let Some((_, after_at)) = without_query.rsplit_once('@') {
        after_at.to_owned()
    } else {
        without_query.to_owned()
    }
}

fn parse_http_url(raw: &str, locale: Locale) -> Result<ParsedHttpUrl, String> {
    let trimmed = raw.trim();
    let invalid_err = || {
        tr(locale, TextKey::SeedInvalidUrlErrFmt)
            .replace("{url}", &sanitize_url_for_error(trimmed))
    };
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid_err());
    }
    let lower = trimmed.to_ascii_lowercase();
    let (scheme, rest) = if lower.starts_with("https://") {
        ("https", &trimmed["https://".len()..])
    } else if lower.starts_with("http://") {
        ("http", &trimmed["http://".len()..])
    } else {
        return Err(invalid_err());
    };
    let sep = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..sep];
    let suffix = &rest[sep..];

    let mut url_secrets = Vec::new();
    let hostport = if let Some((userinfo, hp)) = authority.rsplit_once('@') {
        if !userinfo.is_empty() {
            url_secrets.push(userinfo.to_owned());
            if let Some((_, pass)) = userinfo.split_once(':')
                && !pass.is_empty()
            {
                url_secrets.push(pass.to_owned());
            }
        }
        hp
    } else {
        authority
    };
    if hostport.is_empty() {
        return Err(invalid_err());
    }
    let normalized_hostport = normalize_hostport(hostport).ok_or_else(invalid_err)?;
    let origin = format!("{scheme}://{normalized_hostport}");

    let without_frag = suffix.split('#').next().unwrap_or("");
    let (raw_path, raw_query) = match without_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_frag, None),
    };
    let path = if raw_path.is_empty() {
        "/".to_owned()
    } else if raw_path.starts_with('/') {
        raw_path.to_owned()
    } else {
        format!("/{raw_path}")
    };

    let mut query_keys = Vec::new();
    if let Some(q) = raw_query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k.trim(), v.trim()),
                None => (pair.trim(), ""),
            };
            if !k.is_empty() && !query_keys.iter().any(|ek| ek == k) {
                query_keys.push(k.to_owned());
            }
            if !v.is_empty() && is_sensitive_query_key(k) {
                url_secrets.push(v.to_owned());
            }
        }
    }

    Ok(ParsedHttpUrl {
        origin,
        path,
        query_keys,
        url_secrets,
    })
}

fn normalize_hostport(hostport: &str) -> Option<String> {
    if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        let host = &hostport[..=close];
        if host.len() <= 2 {
            return None;
        }
        let tail = &hostport[close + 1..];
        if tail.is_empty() {
            return Some(host.to_ascii_lowercase());
        }
        let port = tail.strip_prefix(':')?;
        if !is_valid_port(port) {
            return None;
        }
        return Some(format!("{}:{port}", host.to_ascii_lowercase()));
    }
    match hostport.split_once(':') {
        Some((host, port)) => {
            if host.is_empty() || host.contains(':') || !is_valid_port(port) {
                return None;
            }
            Some(format!("{}:{port}", host.to_ascii_lowercase()))
        }
        None => {
            if hostport.is_empty() {
                return None;
            }
            Some(hostport.to_ascii_lowercase())
        }
    }
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn strip_matching_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
        {
            return &trimmed[1..trimmed.len() - 1];
        }
    }
    trimmed
}

pub(super) fn parse_har_seed(
    raw_path: &str,
    workdir: &Path,
    locale: Locale,
) -> Result<ParsedSeed, String> {
    let clean_path = strip_matching_quotes(raw_path);
    let candidate = Path::new(clean_path);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        workdir.join(candidate)
    };
    if !resolved.is_file() {
        return Err(tr(locale, TextKey::SeedFileNotFoundErrFmt)
            .replace("{path}", &resolved.display().to_string()));
    }
    let content = std::fs::read_to_string(&resolved).map_err(|err| {
        tr(locale, TextKey::SeedFileReadErrFmt)
            .replace("{path}", &resolved.display().to_string())
            .replace("{err}", &err.to_string())
    })?;
    let json: Value = serde_json::from_str(&content).map_err(|err| {
        tr(locale, TextKey::SeedMalformedHarErrFmt)
            .replace("{path}", &resolved.display().to_string())
            .replace("{err}", &err.to_string())
    })?;
    let entries = json
        .get("log")
        .and_then(|l| l.get("entries"))
        .and_then(|e| e.as_array())
        .ok_or_else(|| {
            tr(locale, TextKey::SeedMalformedHarErrFmt)
                .replace("{path}", &resolved.display().to_string())
                .replace("{err}", "missing log.entries array")
        })?;

    let mut acc = SeedAccumulator::default();
    for entry in entries {
        let Some(req) = entry.get("request").and_then(|r| r.as_object()) else {
            continue;
        };
        let Some(raw_url) = req.get("url").and_then(|u| u.as_str()) else {
            continue;
        };
        let Ok(parsed_url) = parse_http_url(raw_url, locale) else {
            continue;
        };
        for s in parsed_url.url_secrets {
            acc.push_secret(&s);
        }
        acc.push_origin(&parsed_url.origin);
        let method = req
            .get("method")
            .and_then(|m| m.as_str())
            .map(|m| m.trim().to_ascii_uppercase())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "GET".to_owned());
        acc.push_route(&method, &parsed_url.path, parsed_url.query_keys);

        if let Some(headers) = req.get("headers").and_then(|h| h.as_array()) {
            for hdr in headers {
                let Some(name) = hdr.get("name").and_then(|n| n.as_str()) else {
                    continue;
                };
                let Some(val) = hdr.get("value").and_then(|v| v.as_str()) else {
                    continue;
                };
                acc.ingest_header(name, val);
            }
        }
        if let Some(cookies) = req.get("cookies").and_then(|c| c.as_array()) {
            for c in cookies {
                let Some(name) = c.get("name").and_then(|n| n.as_str()) else {
                    continue;
                };
                let Some(val) = c.get("value").and_then(|v| v.as_str()) else {
                    continue;
                };
                acc.ingest_cookie_pair(name, val);
            }
        }
    }

    if acc.is_empty() {
        return Err(tr(locale, TextKey::SeedHarNoValidEntriesErr).to_owned());
    }
    Ok(acc.finish(SeedSourceKind::HarFile))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuoteState {
    None,
    Single,
    Double,
    AnsiC,
}

fn tokenize_shell_args(input: &str) -> Result<Vec<String>, ()> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut has_token = false;
    let mut state = QuoteState::None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match state {
            QuoteState::None => match ch {
                c if c.is_whitespace() => {
                    if has_token {
                        tokens.push(std::mem::take(&mut cur));
                        has_token = false;
                    }
                }
                '\'' => {
                    has_token = true;
                    state = QuoteState::Single;
                }
                '"' => {
                    has_token = true;
                    state = QuoteState::Double;
                }
                '$' if chars.peek() == Some(&'\'') => {
                    chars.next();
                    has_token = true;
                    state = QuoteState::AnsiC;
                }
                '\\' => match chars.peek().copied() {
                    Some('\r') => {
                        chars.next();
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    }
                    Some('\n') => {
                        chars.next();
                    }
                    Some(next) => {
                        chars.next();
                        cur.push(next);
                        has_token = true;
                    }
                    None => {
                        cur.push('\\');
                        has_token = true;
                    }
                },
                other => {
                    cur.push(other);
                    has_token = true;
                }
            },
            QuoteState::Single => {
                if ch == '\'' {
                    state = QuoteState::None;
                } else {
                    cur.push(ch);
                }
            }
            QuoteState::Double => match ch {
                '"' => state = QuoteState::None,
                '\\' => match chars.peek().copied() {
                    Some('\r') => {
                        chars.next();
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    }
                    Some('\n') => {
                        chars.next();
                    }
                    Some(next @ ('"' | '\\' | '$' | '`')) => {
                        chars.next();
                        cur.push(next);
                    }
                    Some(next) => {
                        chars.next();
                        cur.push('\\');
                        cur.push(next);
                    }
                    None => return Err(()),
                },
                other => cur.push(other),
            },
            QuoteState::AnsiC => match ch {
                '\'' => state = QuoteState::None,
                '\\' => match chars.next() {
                    Some('n') => cur.push('\n'),
                    Some('r') => cur.push('\r'),
                    Some('t') => cur.push('\t'),
                    Some(esc) => cur.push(esc),
                    None => return Err(()),
                },
                other => cur.push(other),
            },
        }
    }

    if state != QuoteState::None {
        return Err(());
    }
    if has_token {
        tokens.push(cur);
    }
    Ok(tokens)
}

fn is_data_flag(flag: &str) -> bool {
    matches!(
        flag,
        "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-urlencode" | "--data-ascii"
    )
}

fn is_ignored_value_flag(flag: &str) -> bool {
    matches!(
        flag,
        "-A" | "--user-agent"
            | "-e"
            | "--referer"
            | "-F"
            | "--form"
            | "--form-string"
            | "-o"
            | "--output"
            | "-w"
            | "--write-out"
            | "-m"
            | "--max-time"
            | "--connect-timeout"
            | "-x"
            | "--proxy"
            | "--resolve"
            | "--cacert"
            | "--cert"
            | "--key"
            | "-c"
            | "--cookie-jar"
            | "-D"
            | "--dump-header"
            | "--retry"
            | "-T"
            | "--upload-file"
            | "--interface"
    )
}

fn is_known_boolean_flag(flag: &str) -> bool {
    if matches!(
        flag,
        "--compressed"
            | "--location"
            | "--insecure"
            | "--silent"
            | "--show-error"
            | "--verbose"
            | "--fail"
            | "--get"
            | "--head"
            | "--http1.1"
            | "--http2"
            | "--http3"
            | "--tlsv1.2"
            | "--tlsv1.3"
            | "--anyauth"
            | "--basic"
            | "--digest"
            | "--ntlm"
            | "--negotiate"
    ) {
        return true;
    }
    if flag.starts_with('-') && !flag.starts_with("--") && flag.len() >= 2 {
        return flag[1..]
            .chars()
            .all(|c| matches!(c, 's' | 'S' | 'L' | 'k' | 'i' | 'v' | 'f' | 'G' | 'I'));
    }
    false
}

pub(super) fn parse_curl_seed(raw: &str, locale: Locale) -> Result<ParsedSeed, String> {
    let tokens = tokenize_shell_args(raw)
        .map_err(|()| tr(locale, TextKey::SeedInvalidCurlErr).to_owned())?;
    let Some(first) = tokens.first() else {
        return Err(tr(locale, TextKey::SeedInvalidCurlErr).to_owned());
    };
    if !first.eq_ignore_ascii_case("curl") {
        return Err(tr(locale, TextKey::SeedInvalidCurlErr).to_owned());
    }

    let mut acc = SeedAccumulator::default();
    let mut explicit_method: Option<String> = None;
    let mut force_get = false;
    let mut saw_data = false;
    let mut raw_url: Option<String> = None;
    let mut idx = 1usize;

    while idx < tokens.len() {
        let tok = &tokens[idx];
        if tok == "-X" || tok == "--request" {
            let val = tokens
                .get(idx + 1)
                .ok_or_else(|| tr(locale, TextKey::SeedInvalidCurlErr).to_owned())?;
            explicit_method = Some(val.trim().to_ascii_uppercase());
            idx += 2;
        } else if let Some(val) = tok.strip_prefix("--request=") {
            explicit_method = Some(val.trim().to_ascii_uppercase());
            idx += 1;
        } else if let Some(val) = tok.strip_prefix("-X")
            && !val.is_empty()
        {
            explicit_method = Some(val.trim().to_ascii_uppercase());
            idx += 1;
        } else if tok == "--url" {
            let val = tokens
                .get(idx + 1)
                .ok_or_else(|| tr(locale, TextKey::SeedInvalidCurlErr).to_owned())?;
            raw_url = Some(val.clone());
            idx += 2;
        } else if let Some(val) = tok.strip_prefix("--url=") {
            raw_url = Some(val.to_owned());
            idx += 1;
        } else if tok == "-H" || tok == "--header" {
            let hdr = tokens
                .get(idx + 1)
                .ok_or_else(|| tr(locale, TextKey::SeedInvalidCurlErr).to_owned())?;
            if let Some((name, val)) = hdr.split_once(':') {
                acc.ingest_header(name, val);
            }
            idx += 2;
        } else if let Some(hdr) = tok.strip_prefix("--header=") {
            if let Some((name, val)) = hdr.split_once(':') {
                acc.ingest_header(name, val);
            }
            idx += 1;
        } else if let Some(hdr) = tok.strip_prefix("-H")
            && !hdr.is_empty()
        {
            if let Some((name, val)) = hdr.split_once(':') {
                acc.ingest_header(name, val);
            }
            idx += 1;
        } else if tok == "-b" || tok == "--cookie" {
            let val = tokens
                .get(idx + 1)
                .ok_or_else(|| tr(locale, TextKey::SeedInvalidCurlErr).to_owned())?;
            if val.contains('=') {
                acc.ingest_cookie_header(val);
            }
            idx += 2;
        } else if let Some(val) = tok.strip_prefix("--cookie=") {
            if val.contains('=') {
                acc.ingest_cookie_header(val);
            }
            idx += 1;
        } else if let Some(val) = tok.strip_prefix("-b")
            && !val.is_empty()
        {
            if val.contains('=') {
                acc.ingest_cookie_header(val);
            }
            idx += 1;
        } else if tok == "-u" || tok == "--user" {
            let val = tokens
                .get(idx + 1)
                .ok_or_else(|| tr(locale, TextKey::SeedInvalidCurlErr).to_owned())?;
            acc.ingest_basic_user(val);
            idx += 2;
        } else if let Some(val) = tok.strip_prefix("--user=") {
            acc.ingest_basic_user(val);
            idx += 1;
        } else if let Some(val) = tok.strip_prefix("-u")
            && !val.is_empty()
        {
            acc.ingest_basic_user(val);
            idx += 1;
        } else if is_data_flag(tok) {
            saw_data = true;
            if idx + 1 >= tokens.len() {
                return Err(tr(locale, TextKey::SeedInvalidCurlErr).to_owned());
            }
            idx += 2;
        } else if tok.starts_with("--data") && tok.contains('=') {
            saw_data = true;
            idx += 1;
        } else if let Some(val) = tok.strip_prefix("-d")
            && !val.is_empty()
        {
            saw_data = true;
            idx += 1;
        } else if tok == "-G" || tok == "--get" {
            force_get = true;
            idx += 1;
        } else if tok == "-I" || tok == "--head" {
            if explicit_method.is_none() {
                explicit_method = Some("HEAD".to_owned());
            }
            idx += 1;
        } else if is_ignored_value_flag(tok) {
            idx += 2;
        } else if is_known_boolean_flag(tok) || (tok.starts_with("--") && tok.contains('=')) {
            if tok.starts_with('-') && !tok.starts_with("--") {
                if tok.contains('G') {
                    force_get = true;
                }
                if tok.contains('I') && explicit_method.is_none() {
                    explicit_method = Some("HEAD".to_owned());
                }
            }
            idx += 1;
        } else if tok.starts_with('-') {
            idx += 1;
        } else {
            let is_http = tok.to_ascii_lowercase().starts_with("http://")
                || tok.to_ascii_lowercase().starts_with("https://");
            if raw_url.is_none() || is_http {
                if raw_url.is_none() {
                    raw_url = Some(tok.clone());
                } else if is_http {
                    let prev_is_http = raw_url.as_ref().is_some_and(|u| {
                        let l = u.to_ascii_lowercase();
                        l.starts_with("http://") || l.starts_with("https://")
                    });
                    if !prev_is_http {
                        raw_url = Some(tok.clone());
                    }
                }
            }
            idx += 1;
        }
    }

    let Some(url_str) = raw_url else {
        return Err(tr(locale, TextKey::SeedInvalidCurlErr).to_owned());
    };
    let parsed_url = parse_http_url(&url_str, locale)?;
    for s in parsed_url.url_secrets {
        acc.push_secret(&s);
    }
    acc.push_origin(&parsed_url.origin);

    let method = if force_get {
        explicit_method.unwrap_or_else(|| "GET".to_owned())
    } else if let Some(m) = explicit_method {
        m
    } else if saw_data {
        "POST".to_owned()
    } else {
        "GET".to_owned()
    };
    acc.push_route(&method, &parsed_url.path, parsed_url.query_keys);

    Ok(acc.finish(SeedSourceKind::CurlCommand))
}
