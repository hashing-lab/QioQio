use super::*;

const MAX_PERCENT_DECODE_PASSES: usize = 16;
const KNOWN_DOCKER_SOCKET_PATHS: [&str; 2] = ["/var/run/docker.sock", "/run/docker.sock"];

fn percent_decode_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_decode_recursive(raw: &str) -> (String, bool) {
    let mut decoded = raw.to_owned();
    for _ in 0..MAX_PERCENT_DECODE_PASSES {
        let next = percent_decode_once(&decoded);
        if next == decoded {
            return (decoded, true);
        }
        decoded = next;
    }
    let stabilized = percent_decode_once(&decoded) == decoded;
    (decoded, stabilized)
}

fn normalize_for_socket_check(raw: &str) -> String {
    let (decoded, _) = percent_decode_recursive(raw);
    let lowered = decoded.replace('\\', "/").to_ascii_lowercase();
    let normalized = normalize_lexical(Path::new(&lowered));
    normalized.to_string_lossy().into_owned()
}

pub(crate) fn reject_if_docker_sock_str(raw: &str, context: &str) -> CoreResult<()> {
    let (decoded, stabilized) = percent_decode_recursive(raw);
    if !stabilized {
        return Err(CoreError::SafetyViolation(format!(
            "excessive nested percent-encoding in {context}: '{raw}'"
        )));
    }
    let lowered = decoded.replace('\\', "/").to_ascii_lowercase();
    let norm = normalize_lexical(Path::new(&lowered))
        .to_string_lossy()
        .into_owned();
    let raw_lower = raw.to_ascii_lowercase();
    if norm.contains("docker.sock") || raw_lower.contains("docker.sock") {
        return Err(CoreError::SafetyViolation(format!(
            "forbidden docker.sock reference in {context}: '{raw}'"
        )));
    }
    Ok(())
}

fn is_forbidden_socket_ancestor(path: &Path) -> bool {
    let norm = normalize_lexical(path);
    if !norm.is_absolute() {
        return false;
    }
    let lower = PathBuf::from(norm.to_string_lossy().to_ascii_lowercase());
    KNOWN_DOCKER_SOCKET_PATHS.iter().any(|sock| {
        let sock_path = Path::new(sock);
        sock_path.starts_with(&norm)
            || sock_path.starts_with(&lower)
            || norm.starts_with(sock_path)
            || lower.starts_with(sock_path)
    })
}

pub(crate) fn validate_mount_source_path(src_str: &str, context: &str) -> CoreResult<()> {
    reject_if_docker_sock_str(src_str, context)?;

    let norm = normalize_for_socket_check(src_str);
    let norm_path = Path::new(&norm);
    if is_forbidden_socket_ancestor(norm_path) {
        return Err(CoreError::SafetyViolation(format!(
            "forbidden parent mount source '{src_str}' in {context} could expose host docker.sock"
        )));
    }

    let src_path = Path::new(src_str);
    if src_path.is_absolute()
        || src_str.starts_with('.')
        || src_str.contains('/')
        || std::fs::symlink_metadata(src_path).is_ok()
    {
        match canonicalize_with_nonexistent_tail(src_path) {
            Ok(resolved) => {
                let resolved_str = resolved.to_string_lossy();
                reject_if_docker_sock_str(&resolved_str, context)?;
                if is_forbidden_socket_ancestor(&resolved) {
                    return Err(CoreError::SafetyViolation(format!(
                        "mount source '{src_str}' resolves to forbidden host path '{}'",
                        resolved.display()
                    )));
                }
                if resolved.is_dir()
                    && std::fs::symlink_metadata(resolved.join("docker.sock")).is_ok()
                {
                    return Err(CoreError::SafetyViolation(format!(
                        "directory mount source '{}' contains docker.sock",
                        resolved.display()
                    )));
                }
            }
            Err(err @ CoreError::SafetyViolation(_)) => return Err(err),
            Err(_) => {}
        }
    }

    if let Ok(meta) = std::fs::symlink_metadata(src_path)
        && meta.file_type().is_symlink()
        && let Ok(link_target) = std::fs::read_link(src_path)
    {
        reject_if_docker_sock_str(&link_target.to_string_lossy(), context)?;
    }

    Ok(())
}

fn unquote_csv_token(token: &str) -> String {
    let trimmed = token.trim();
    let mut out = String::with_capacity(trimmed.len());
    let mut quote: Option<char> = None;
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    if q == '"' && chars.peek() == Some(&'"') {
                        chars.next();
                        out.push('"');
                    } else {
                        quote = None;
                    }
                } else {
                    out.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                _ => out.push(ch),
            },
        }
    }
    out
}

fn split_csv_fields_raw(input: &str) -> CoreResult<Vec<String>> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        current.push(ch);
        match quote {
            Some(q) => {
                if ch == q {
                    if q == '"' && chars.peek() == Some(&'"') {
                        if let Some(next_ch) = chars.next() {
                            current.push(next_ch);
                        }
                    } else {
                        quote = None;
                    }
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                ',' => {
                    current.pop();
                    fields.push(std::mem::take(&mut current));
                }
                _ => {}
            },
        }
    }

    if quote.is_some() {
        return Err(CoreError::SafetyViolation(format!(
            "unterminated quote in --mount specification: '{input}'"
        )));
    }
    fields.push(current);
    Ok(fields)
}

fn find_unquoted_eq(field: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut chars = field.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    if q == '"' && chars.peek().is_some_and(|(_, next_ch)| *next_ch == '"') {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '=' => return Some(idx),
                _ => {}
            },
        }
    }
    None
}

fn extract_volume_sources(spec: &str) -> Vec<String> {
    // Handle `src:dst[:opts]` including quoted volume source tokens.
    let mut candidates = Vec::new();
    let raw_src = spec.split(':').next().unwrap_or(spec);
    candidates.push(raw_src.to_owned());

    let unquoted_raw_src = unquote_csv_token(raw_src);
    if !candidates.contains(&unquoted_raw_src) {
        candidates.push(unquoted_raw_src);
    }

    let unquoted_spec = unquote_csv_token(spec);
    if unquoted_spec != spec {
        let from_unquoted = unquoted_spec.split(':').next().unwrap_or(&unquoted_spec);
        let from_unquoted_clean = unquote_csv_token(from_unquoted);
        if !candidates.contains(&from_unquoted_clean) {
            candidates.push(from_unquoted_clean);
        }
    }

    candidates
}

fn extract_mount_sources(mount_spec: &str) -> CoreResult<Vec<String>> {
    let mut sources = Vec::new();
    for raw_field in split_csv_fields_raw(mount_spec)? {
        let trimmed = raw_field.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = if let Some(eq_idx) = find_unquoted_eq(trimmed) {
            let key = unquote_csv_token(&trimmed[..eq_idx])
                .trim()
                .to_ascii_lowercase();
            let val = unquote_csv_token(&trimmed[eq_idx + 1..]);
            Some((key, val))
        } else {
            let unquoted = unquote_csv_token(trimmed);
            unquoted
                .split_once('=')
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), unquote_csv_token(v)))
        };
        if let Some((key, val)) = parsed
            && (key == "src" || key == "source")
        {
            sources.push(val);
        }
    }
    Ok(sources)
}

/// Parses a short-flag token (`-v`, `-dv`, `-dv/src:/dst`, `-dv=/src:/dst`, etc.)
/// to detect volume mounts while avoiding value-taking short flags whose values happen to contain `'v'`.
fn parse_short_volume_flag(arg: &str) -> Option<Option<&str>> {
    let rest = arg.strip_prefix('-')?;
    if rest.is_empty() || rest.starts_with('-') {
        return None;
    }
    for (offset, ch) in rest.char_indices() {
        if ch == 'v' {
            let after = &rest[offset + ch.len_utf8()..];
            if after.is_empty() {
                return Some(None);
            }
            let spec = after.strip_prefix('=').unwrap_or(after);
            return Some(Some(spec));
        }
        if matches!(ch, 'e' | 'w' | 'u' | 'p' | 'l' | 'm' | 'h' | 'a' | 'c') {
            return None;
        }
    }
    None
}

/// Validates a full `docker` CLI argument vector, failing closed with `CoreError::SafetyViolation`
/// if any flag, volume, `--mount`, environment setting, or host symlink exposes `docker.sock`.
pub fn validate_docker_args(args: &[String]) -> CoreResult<()> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        reject_if_docker_sock_str(arg, "docker arg")?;

        if arg == "--volume" {
            if let Some(val) = args.get(idx + 1) {
                for src in extract_volume_sources(val) {
                    validate_mount_source_path(&src, arg)?;
                }
                idx += 2;
                continue;
            }
        } else if let Some(val) = arg.strip_prefix("--volume=") {
            for src in extract_volume_sources(val) {
                validate_mount_source_path(&src, "--volume")?;
            }
        } else if let Some(attached_spec) = parse_short_volume_flag(arg) {
            if let Some(val) = attached_spec {
                for src in extract_volume_sources(val) {
                    validate_mount_source_path(&src, arg)?;
                }
            } else if let Some(val) = args.get(idx + 1) {
                for src in extract_volume_sources(val) {
                    validate_mount_source_path(&src, arg)?;
                }
                idx += 2;
                continue;
            }
        } else if arg == "--mount" {
            if let Some(val) = args.get(idx + 1) {
                reject_if_docker_sock_str(val, "--mount")?;
                for src in extract_mount_sources(val)? {
                    validate_mount_source_path(&src, "--mount")?;
                }
                idx += 2;
                continue;
            }
        } else if let Some(val) = arg.strip_prefix("--mount=") {
            reject_if_docker_sock_str(val, "--mount")?;
            for src in extract_mount_sources(val)? {
                validate_mount_source_path(&src, "--mount")?;
            }
        } else if (arg == "-e" || arg == "--env")
            && let Some(val) = args.get(idx + 1)
        {
            reject_if_docker_sock_str(val, arg)?;
            idx += 2;
            continue;
        }

        idx += 1;
    }
    Ok(())
}
