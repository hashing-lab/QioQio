use super::*;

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

pub(crate) fn parse_curl_seed(raw: &str, locale: Locale) -> Result<ParsedSeed, String> {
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
