use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use serde_json::Value;

use super::candidates::is_acp_command_key;
use super::safety::{collect_value_strings, normalize_json_key, text_has_env_dump_tokens};
use super::types::AcpPermissionRequest;

pub(super) fn build_sensitive_globset(globs: &[String]) -> Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for raw in globs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("~/") {
            let expanded = format!("**/{rest}");
            let g = Glob::new(&expanded)
                .map_err(|err| format!("invalid sensitive glob '{trimmed}': {err}"))?;
            builder.add(g);
        }
        let g = Glob::new(trimmed)
            .map_err(|err| format!("invalid sensitive glob '{trimmed}': {err}"))?;
        builder.add(g);
    }
    builder
        .build()
        .map_err(|err| format!("failed to build sensitive globset: {err}"))
}

pub(super) fn build_high_risk_regexes(patterns: &[String]) -> Result<Vec<Regex>, String> {
    let mut out = Vec::with_capacity(patterns.len());
    for pat in patterns {
        if pat.trim().is_empty() {
            continue;
        }
        let re =
            Regex::new(pat).map_err(|err| format!("invalid high-risk regex '{pat}': {err}"))?;
        out.push(re);
    }
    Ok(out)
}

pub(super) fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

#[derive(Clone, Debug)]
enum OwnedComponent {
    Prefix(std::ffi::OsString),
    RootDir,
    CurDir,
    ParentDir,
    Normal(std::ffi::OsString),
}

impl From<Component<'_>> for OwnedComponent {
    fn from(comp: Component<'_>) -> Self {
        match comp {
            Component::Prefix(p) => Self::Prefix(p.as_os_str().to_os_string()),
            Component::RootDir => Self::RootDir,
            Component::CurDir => Self::CurDir,
            Component::ParentDir => Self::ParentDir,
            Component::Normal(s) => Self::Normal(s.to_os_string()),
        }
    }
}

pub(super) fn canonicalize_with_nonexistent_tail(path: &Path) -> std::io::Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty path",
        ));
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let mut queue: VecDeque<OwnedComponent> = abs.components().map(OwnedComponent::from).collect();
    let mut resolved = PathBuf::new();
    let mut hops: usize = 0;

    while let Some(comp) = queue.pop_front() {
        match comp {
            OwnedComponent::Prefix(p) => resolved.push(p),
            OwnedComponent::RootDir => resolved.push(Component::RootDir.as_os_str()),
            OwnedComponent::CurDir => {}
            OwnedComponent::ParentDir => {
                if !resolved.exists() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!(
                            "parent traversal '..' through non-existent path '{}'",
                            resolved.display()
                        ),
                    ));
                }
                if resolved.file_name().is_none() || !resolved.pop() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "path escapes root",
                    ));
                }
            }
            OwnedComponent::Normal(seg) => {
                resolved.push(seg);
                match std::fs::symlink_metadata(&resolved) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > 16 {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "symlink resolution depth exceeded",
                            ));
                        }
                        let target = std::fs::read_link(&resolved)?;
                        if target.is_absolute() {
                            resolved.clear();
                        } else {
                            resolved.pop();
                        }
                        for target_comp in target.components().rev() {
                            queue.push_front(OwnedComponent::from(target_comp));
                        }
                    }
                    Ok(_) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::NotFound
                                | std::io::ErrorKind::NotADirectory
                                | std::io::ErrorKind::InvalidFilename
                        ) || err.raw_os_error() == Some(36) => {}
                    Err(err) => return Err(err),
                }
            }
        }
    }

    if resolved.as_os_str().is_empty() {
        Ok(PathBuf::from(Component::RootDir.as_os_str()))
    } else {
        Ok(resolved)
    }
}

pub(super) fn is_file_uri(s: &str) -> bool {
    let t = s.trim();
    t.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
}

pub(super) fn extract_embedded_file_uris(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut search_from = 0usize;
    while search_from < s.len() {
        let slice = &s[search_from..];
        let mut found = None;
        for (rel_idx, _) in slice.char_indices() {
            let tail = &slice[rel_idx..];
            let abs_idx = search_from + rel_idx;
            let prev_is_alnum = abs_idx > 0
                && s[..abs_idx]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
            if tail.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://"))
                || (!prev_is_alnum
                    && tail.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("file:/")))
            {
                found = Some(abs_idx);
                break;
            }
        }
        let Some(start) = found else {
            break;
        };
        let rest = &s[start..];
        let end_rel = rest
            .char_indices()
            .find(|&(_, ch)| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '"' | '\'' | '`' | '<' | '>' | ';' | '|' | '&' | ')' | ']' | '}' | ','
                    )
            })
            .map_or(rest.len(), |(idx, _)| idx);
        let uri = &rest[..end_rel];
        if !uri.is_empty() {
            out.push(uri);
        }
        search_from = start + 5;
    }
    out
}

fn percent_decode_file_uri_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            let b = ((hi << 4) | lo) as u8;
            if b == 0 {
                return None;
            }
            decoded.push(b);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return None;
            }
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(decoded).ok()?;
    if s.is_empty() || !s.starts_with('/') {
        return None;
    }
    Some(s)
}

pub(super) fn normalize_file_uri_or_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        let rest = &trimmed[7..];
        let Some(slash_idx) = rest.find('/') else {
            return Some("\0invalid_file_uri".to_owned());
        };
        let authority = &rest[..slash_idx];
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return Some("\0invalid_file_uri".to_owned());
        }
        let local_part = &rest[slash_idx..];
        let before_qf = local_part.split(['?', '#']).next().unwrap_or(local_part);
        return Some(
            percent_decode_file_uri_path(before_qf)
                .unwrap_or_else(|| "\0invalid_file_uri".to_owned()),
        );
    }
    if trimmed.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("file:/")) {
        let local_part = &trimmed[5..];
        let before_qf = local_part.split(['?', '#']).next().unwrap_or(local_part);
        return Some(
            percent_decode_file_uri_path(before_qf)
                .unwrap_or_else(|| "\0invalid_file_uri".to_owned()),
        );
    }
    if is_file_uri(trimmed) {
        return Some("\0invalid_file_uri".to_owned());
    }
    Some(trimmed.to_owned())
}

pub(super) fn has_existing_symlink_prefix(base_dir: &Path, raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') {
        return false;
    }
    let normalized = raw.replace('\\', "/");
    let p = Path::new(&normalized);
    if p.is_absolute() {
        return false;
    }
    let mut cur = base_dir.to_path_buf();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                cur.push(seg);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
            _ => return false,
        }
    }
    false
}

pub(super) fn resolve_acp_candidate_path(raw: &str, workspace_root: &Path) -> std::io::Result<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty or NUL path",
        ));
    }
    let p = Path::new(raw);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace_root.join(p)
    };
    canonicalize_with_nonexistent_tail(&candidate)
}

fn split_simple_shell_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in input.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escape = true;
            continue;
        }
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => cur.push(ch),
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
            }
            None if ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '<' | '>') => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_acp_shell_or_interp_delimiter(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '`' | '\'' | '"' | ',' | '{' | '}' | '$'
        )
}

pub(super) fn expand_acp_shell_tokens(input: &str) -> Vec<String> {
    fn expand_recursive(
        text: &str,
        depth: usize,
        seen: &mut std::collections::BTreeSet<String>,
        out: &mut Vec<String>,
    ) {
        let mut candidates = split_simple_shell_tokens(text);
        if depth > 0 {
            candidates.extend(
                text.split(is_acp_shell_or_interp_delimiter)
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned),
            );
        }
        for tok in candidates {
            if seen.insert(tok.clone()) {
                out.push(tok.clone());
            }
            if depth < 4 && tok.chars().any(is_acp_shell_or_interp_delimiter) {
                expand_recursive(&tok, depth + 1, seen, out);
            }
        }
    }

    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    expand_recursive(input, 0, &mut seen, &mut out);
    out
}

fn collect_scalar_or_array_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                collect_scalar_or_array_strings(item, out);
            }
        }
        _ => {}
    }
}

pub(super) fn collect_acp_command_strings(val: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 32 {
        return;
    }
    match val {
        Value::String(s) if depth == 0 => out.push(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                collect_acp_command_strings(item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            let mut prog_entries = Vec::new();
            let mut cmd_entries = Vec::new();
            let mut arg_parts = Vec::new();
            for (k, v) in map {
                let norm = normalize_json_key(k);
                if matches!(norm.as_str(), "program" | "executable" | "bin") {
                    let mut entry = Vec::new();
                    collect_scalar_or_array_strings(v, &mut entry);
                    if !entry.is_empty() {
                        prog_entries.push(entry.join(" "));
                    }
                } else if matches!(
                    norm.as_str(),
                    "command"
                        | "cmd"
                        | "shell"
                        | "cli"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "exec"
                ) {
                    let mut entry = Vec::new();
                    collect_scalar_or_array_strings(v, &mut entry);
                    if !entry.is_empty() {
                        cmd_entries.push(entry.join(" "));
                    }
                } else if matches!(norm.as_str(), "args" | "arguments" | "argv") {
                    collect_scalar_or_array_strings(v, &mut arg_parts);
                }
                if is_acp_command_key(&norm) {
                    if v.is_object() {
                        collect_acp_command_strings(v, depth + 1, out);
                        if !matches!(norm.as_str(), "args" | "arguments" | "argv") {
                            collect_value_strings(v, out);
                        }
                    } else {
                        if v.is_array() {
                            collect_acp_command_strings(v, depth + 1, out);
                        }
                        let mut key_strs = Vec::new();
                        collect_value_strings(v, &mut key_strs);
                        if key_strs.len() > 1 {
                            out.push(key_strs.join(" "));
                        }
                        out.extend(key_strs);
                    }
                } else {
                    collect_acp_command_strings(v, depth + 1, out);
                }
            }
            if !arg_parts.is_empty() {
                let joined_args = arg_parts.join(" ");
                for p in prog_entries {
                    out.push(format!("{p} {joined_args}"));
                }
                for c in cmd_entries {
                    out.push(format!("{c} {joined_args}"));
                }
            }
        }
        _ => {}
    }
}

pub(super) fn is_acp_env_dump_command(view: &AcpPermissionRequest) -> bool {
    let mut texts = vec![view.title.clone()];
    if let Some(name) = &view.tool_name {
        texts.push(name.clone());
    }
    if let Some(raw) = &view.raw_input {
        collect_acp_command_strings(raw, 0, &mut texts);
    }
    texts.iter().any(|text| text_has_env_dump_tokens(text))
}
