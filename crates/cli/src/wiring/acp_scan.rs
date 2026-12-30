use std::path::Path;

use ipnet::IpNet;
use qioqio_adapters::AcpPermissionRequest;
use serde_json::Value;

use super::acp_guard::AcpPolicyGuard;

#[derive(Default)]
pub(super) struct AcpNetworkTargets {
    pub(super) cidrs: Vec<IpNet>,
    pub(super) domains: Vec<String>,
}

fn is_env_key_names_only_stage(stage_lower: &str) -> bool {
    let tokens: Vec<&str> = stage_lower
        .split_whitespace()
        .map(|t| t.trim_matches(['"', '\'']))
        .filter(|t| !t.is_empty())
        .collect();
    let Some(&cmd) = tokens.first() else {
        return false;
    };
    if matches!(cmd, "cut" | "/usr/bin/cut" | "/bin/cut") {
        let mut has_eq_delim = false;
        let mut field_specs = Vec::new();
        let mut i = 1usize;
        while i < tokens.len() {
            let tok = tokens[i];
            if tok == "-d=" || tok == "--delimiter==" {
                has_eq_delim = true;
            } else if matches!(tok, "-d" | "--delimiter")
                && tokens.get(i + 1).copied() == Some("=")
            {
                has_eq_delim = true;
                i += 1;
            } else if let Some(f) = tok
                .strip_prefix("-f")
                .or_else(|| tok.strip_prefix("--fields="))
            {
                if !f.is_empty() {
                    field_specs.push(f);
                } else if let Some(&next) = tokens.get(i + 1) {
                    field_specs.push(next);
                    i += 1;
                }
            }
            i += 1;
        }
        return has_eq_delim && field_specs.len() == 1 && field_specs[0] == "1";
    }
    if matches!(cmd, "awk" | "/usr/bin/awk" | "gawk" | "mawk") {
        let has_eq_fs = tokens.windows(2).any(|w| w[0] == "-f" && w[1] == "=")
            || tokens.iter().any(|t| *t == "-f=" || *t == "fs==");
        let prints_first_only = stage_lower.contains("$1")
            && !stage_lower.contains("$0")
            && !(2..=9).any(|n| stage_lower.contains(&format!("${n}")));
        return has_eq_fs && prints_first_only;
    }
    if matches!(cmd, "sed" | "/usr/bin/sed" | "/bin/sed") {
        return stage_lower.contains("s/=.*//") || stage_lower.contains("s/=.*$//");
    }
    false
}

pub(super) fn acp_is_env_dump(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("/proc/self/environ") || lower.contains("export -p") {
        return true;
    }
    // Split into command pipelines first (`||` treated as a chain separator, single `|` kept
    // intact so we can detect key-names-only filters such as `env | cut -d= -f1`).
    let normalized = lower.replace("||", ";");
    for pipeline in normalized.split([';', '&', '\n', '\r', '`', '(', ')']) {
        let stages: Vec<&str> = pipeline.split('|').collect();
        for (idx, seg) in stages.iter().enumerate() {
            let tokens: Vec<&str> = seg
                .split_whitespace()
                .map(|t| t.trim_matches(['"', '\'']))
                .filter(|t| !t.is_empty())
                .collect();
            let Some(&first) = tokens.first() else {
                continue;
            };
            if matches!(first, "printenv" | "/usr/bin/printenv" | "/bin/printenv") {
                return true;
            }
            if matches!(first, "env" | "/usr/bin/env" | "/bin/env") {
                // Bare `env` / `env -0` / `env -i` dumps the environment, whereas
                // `env FOO=bar cmd` or `/usr/bin/env python3 script.py` launches a program.
                // Skip shell redirection operators and their filename targets (e.g. `env > leak.txt`).
                let mut has_launched_command = false;
                let mut skip_next_redir_target = false;
                for &tok in &tokens[1..] {
                    if skip_next_redir_target {
                        skip_next_redir_target = false;
                        continue;
                    }
                    if matches!(tok, ">" | ">>" | "1>" | "1>>" | "2>" | "2>>" | "&>" | "<" | "<<") {
                        skip_next_redir_target = true;
                        continue;
                    }
                    if tok.starts_with('>')
                        || tok.starts_with('<')
                        || tok.starts_with("1>")
                        || tok.starts_with("2>")
                        || tok.starts_with("&>")
                    {
                        continue;
                    }
                    if !tok.starts_with('-') && !tok.contains('=') {
                        has_launched_command = true;
                        break;
                    }
                }
                if !has_launched_command {
                    let has_redir = seg.contains('>');
                    let piped_to_names_only = !has_redir
                        && stages
                            .get(idx + 1)
                            .is_some_and(|next| is_env_key_names_only_stage(next));
                    if !piped_to_names_only {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn is_command_abs_fs_path_token(c: &str) -> bool {
    let Some(rest) = c.strip_prefix('/') else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('/') || c == "/dev/null" {
        return false;
    }
    let first = rest.as_bytes()[0];
    if !(first.is_ascii_alphanumeric() || matches!(first, b'.' | b'_' | b'~')) {
        return false;
    }
    // Real absolute host paths in shell commands either traverse a directory
    // (`/etc/passwd`, `/tmp/out`), target a root dotfile (`/.env`), or reference
    // an actual top-level entry (`/etc`, `/home`, `/root`). Single-segment tokens
    // like `/bridgeAddress` (from `owner()/bridgeAddress()` in inline scripts) or
    // `/g` (sed flags) are not filesystem paths.
    rest.contains('/') || rest.starts_with('.') || Path::new(c).symlink_metadata().is_ok()
}

pub(super) fn acp_collect_structured_paths(val: &Value) -> Vec<String> {
    fn walk(v: &Value, key_hint: &str, depth: usize, out: &mut Vec<String>) {
        if depth > 32 {
            out.push("..".to_owned());
            return;
        }
        match v {
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    return;
                }
                let is_path_key = matches!(
                    key_hint,
                    "path" | "filepath" | "cwd" | "dir" | "directory" | "target" | "targetpath"
                        | "targetfile" | "oldpath" | "newpath" | "location" | "locations"
                        | "uri" | "fileuri"
                );
                let is_prose_or_body_key = matches!(
                    key_hint,
                    "content"
                        | "contents"
                        | "newstring"
                        | "oldstring"
                        | "newtext"
                        | "oldtext"
                        | "text"
                        | "body"
                        | "prompt"
                        | "description"
                        | "message"
                        | "summary"
                );
                let looks_like_single_line_path = !t.contains('\n')
                    && !t.contains('\r')
                    && (t.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
                        || (t.starts_with('/') && !t.starts_with("//"))
                        || t.starts_with("../")
                        || t.starts_with("~/"));
                if is_path_key || (!is_prose_or_body_key && looks_like_single_line_path) {
                    out.push(t.to_owned());
                } else if matches!(
                    key_hint,
                    "command"
                        | "cmd"
                        | "code"
                        | "script"
                        | "exec"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "args"
                        | "arguments"
                        | "argv"
                ) {
                    for tok in t.split(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | '(' | '$')) {
                        let c = tok.trim_matches('`');
                        if c.is_empty() {
                            continue;
                        }
                        if is_command_abs_fs_path_token(c)
                            || c.starts_with("~/")
                            || c.contains("../")
                            || c == ".env"
                            || c.starts_with(".env.")
                            || c.ends_with(".pem")
                            || c.ends_with(".key")
                            || c.starts_with("id_rsa")
                            || c.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
                        {
                            out.push(c.to_owned());
                        }
                    }
                }
            }
            Value::Array(arr) => arr.iter().for_each(|i| walk(i, key_hint, depth + 1, out)),
            Value::Object(map) => {
                for (k, child) in map {
                    let norm: String = k.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
                    walk(child, &norm, depth + 1, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(val, "", 0, &mut out);
    out
}

fn parse_ipv4_shorthand(raw: &str) -> Option<std::net::IpAddr> {
    if let Ok(ip) = raw.parse::<std::net::IpAddr>() {
        return Some(ip);
    }
    let parts: Vec<&str> = raw.split('.').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let a = parts[0].parse::<u8>().ok()?;
    let ip = match parts.len() {
        2 => {
            let tail = parts[1].parse::<u32>().ok()?;
            if tail > 0x00ff_ffff { return None; }
            std::net::Ipv4Addr::new(a, ((tail >> 16) & 0xff) as u8, ((tail >> 8) & 0xff) as u8, (tail & 0xff) as u8)
        }
        3 => {
            let b = parts[1].parse::<u8>().ok()?;
            let tail = parts[2].parse::<u16>().ok()?;
            std::net::Ipv4Addr::new(a, b, (tail >> 8) as u8, (tail & 0xff) as u8)
        }
        _ => return None,
    };
    Some(std::net::IpAddr::V4(ip))
}

pub(super) fn acp_extract_network_targets(val: &Value) -> std::result::Result<AcpNetworkTargets, String> {
    let mut strings = Vec::new();
    AcpPolicyGuard::collect_json_strings(val, &mut strings);
    let mut out = AcpNetworkTargets::default();
    for raw in strings {
        for tok in raw.split_whitespace() {
            let clean = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '('));
            if let Some((_, rest)) = clean.split_once("://") {
                if clean.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
                    continue;
                }
                let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
                let host_only = host_port.rsplit_once('@').map_or(host_port, |(_, h)| h);
                let host = if let Some(b) = host_only.strip_prefix('[') {
                    b.split(']').next().unwrap_or("")
                } else {
                    host_only.split(':').next().unwrap_or("")
                };
                if let Some(ip) = parse_ipv4_shorthand(host) {
                    out.cidrs.push(IpNet::from(ip));
                } else if !host.is_empty() {
                    out.domains.push(host.to_ascii_lowercase());
                }
            } else if let Ok(net) = clean.parse::<IpNet>() {
                out.cidrs.push(net);
            } else if let Some(ip) = parse_ipv4_shorthand(clean) {
                out.cidrs.push(IpNet::from(ip));
            }
        }
    }
    Ok(out)
}


impl AcpPolicyGuard {
    pub(super) fn collect_json_strings(val: &Value, out: &mut Vec<String>) {
        match val {
            Value::String(s) => out.push(s.clone()),
            Value::Array(arr) => {
                for item in arr {
                    Self::collect_json_strings(item, out);
                }
            }
            Value::Object(map) => {
                for v in map.values() {
                    Self::collect_json_strings(v, out);
                }
            }
            _ => {}
        }
    }

    pub(super) fn contains_docker_sock(view: &AcpPermissionRequest) -> bool {
        if view
            .tool_name
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("docker.sock"))
            || view.title.to_ascii_lowercase().contains("docker.sock")
            || view
                .locations
                .iter()
                .any(|p| p.to_string_lossy().to_ascii_lowercase().contains("docker.sock"))
        {
            return true;
        }
        if let Some(raw) = &view.raw_input {
            let mut strings = Vec::new();
            Self::collect_json_strings(raw, &mut strings);
            if strings
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("docker.sock"))
            {
                return true;
            }
        }
        false
    }

    pub(super) fn normalize_bb_name(raw: &str) -> &str {
        let lower = raw.trim();
        let stripped = if let Some(rest) = lower.strip_prefix("mcp__") {
            rest.split_once("__").map_or(rest, |(_, tail)| tail)
        } else if let Some((_, tail)) = lower.rsplit_once('/') {
            tail
        } else if let Some((_, tail)) = lower.rsplit_once('.') {
            tail
        } else {
            lower
        };
        let stripped = stripped.strip_prefix("mcp_").unwrap_or(stripped);
        stripped
            .strip_prefix("qioqio-blackboard_")
            .or_else(|| stripped.strip_prefix("qioqio_blackboard_"))
            .unwrap_or(stripped)
    }

    pub(super) fn normalize_harness_tool_name(raw: &str) -> &str {
        let lower = raw.trim();
        let stripped = if let Some(rest) = lower.strip_prefix("mcp__") {
            rest.split_once("__").map_or(rest, |(_, tail)| tail)
        } else if let Some((_, tail)) = lower.rsplit_once('/') {
            tail
        } else if let Some((_, tail)) = lower.rsplit_once('.') {
            tail
        } else {
            lower
        };
        let stripped = stripped.strip_prefix("mcp_").unwrap_or(stripped);
        stripped
            .strip_prefix("qioqio-harness_")
            .or_else(|| stripped.strip_prefix("qioqio_harness_"))
            .unwrap_or(stripped)
    }

    pub(super) fn has_shell_metacharacters(s: &str) -> bool {
        s.contains("&&")
            || s.contains("||")
            || s.contains("$(")
            || s.contains("${")
            || s.contains("<(")
            || s.contains(">(")
            || s.chars()
                .any(|c| matches!(c, ';' | '|' | '&' | '`' | '>' | '<' | '\n' | '\r'))
    }

    pub(super) fn normalize_json_key(k: &str) -> String {
        k.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    }

    pub(super) fn is_acp_command_key(norm: &str) -> bool {
        matches!(
            norm,
            "command"
                | "cmd"
                | "shell"
                | "script"
                | "code"
                | "exec"
                | "argv"
                | "commandline"
                | "shellcommand"
                | "runcommand"
                | "program"
                | "executable"
                | "bin"
                | "args"
                | "arguments"
                | "cli"
        )
    }

    pub(super) fn is_acp_expanded_path_key(norm: &str) -> bool {
        matches!(
            norm,
            "path"
                | "paths"
                | "file"
                | "files"
                | "filepath"
                | "filepaths"
                | "target"
                | "targets"
                | "targetpath"
                | "targetpaths"
                | "oldpath"
                | "newpath"
                | "dir"
                | "dirpath"
                | "directory"
                | "root"
                | "rootpath"
                | "cwd"
                | "cwdpath"
                | "workdir"
                | "workingdir"
                | "workingdirectory"
                | "from"
                | "to"
                | "source"
                | "sources"
                | "sourcepath"
                | "src"
                | "srcpath"
                | "destination"
                | "destinations"
                | "dest"
                | "dst"
                | "dstpath"
                | "filename"
                | "output"
                | "outputpath"
                | "inputpath"
                | "location"
                | "locations"
                | "base"
                | "basedir"
                | "basepath"
                | "symlink"
                | "link"
                | "linktarget"
                | "targetfile"
                | "targetfiles"
                | "sourcefile"
                | "sourcefiles"
                | "srcfile"
                | "srcfiles"
                | "destfile"
                | "destfiles"
                | "destinationfile"
                | "destinationfiles"
                | "dstfile"
                | "dstfiles"
                | "relpath"
                | "relpaths"
                | "relativepath"
                | "relativepaths"
                | "fspath"
                | "fspaths"
                | "localpath"
                | "fileuri"
                | "fileuris"
                | "filepathuri"
                | "filepathuris"
                | "pathuri"
                | "symlinktarget"
                | "inputfile"
                | "outputfile"
                | "oldfile"
                | "newfile"
                | "editfile"
                | "patchfile"
                | "configfile"
                | "docuri"
                | "resourceuri"
                | "uri"
                | "uris"
        )
    }

    pub(super) fn is_acp_prose_or_meta_key(norm: &str) -> bool {
        matches!(
            norm,
            "content"
                | "newcontent"
                | "oldcontent"
                | "body"
                | "text"
                | "value"
                | "note"
                | "message"
                | "msg"
                | "description"
                | "prompt"
                | "question"
                | "answer"
                | "pattern"
                | "regex"
                | "query"
                | "title"
                | "reason"
                | "summary"
                | "key"
                | "layer"
                | "kind"
                | "author"
                | "owner"
                | "prefix"
                | "starthash"
                | "endhash"
                | "operation"
                | "language"
                | "mode"
                | "id"
                | "toolcallid"
                | "sessionid"
                | "name"
                | "toolname"
                | "type"
                | "status"
        )
    }

    pub(super) fn is_file_uri_str(s: &str) -> bool {
        let t = s.trim();
        t.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    }

    pub(super) fn has_non_file_uri_scheme(s: &str) -> bool {
        let Some((scheme, _)) = s.trim().split_once("://") else {
            return false;
        };
        !scheme.eq_ignore_ascii_case("file")
    }

    pub(super) fn extract_embedded_file_uris(s: &str) -> Vec<String> {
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
                out.push(uri.to_owned());
            }
            search_from = start + 5;
        }
        out
    }

    pub(super) fn push_filtered_paths(extracted: Vec<String>, out: &mut Vec<String>) {
        for p in extracted {
            if !Self::has_non_file_uri_scheme(&p) {
                out.push(p);
            } else {
                out.extend(Self::extract_embedded_file_uris(&p));
            }
        }
    }

    pub(super) fn relative_path_hits_symlink(base: &Path, raw: &str) -> bool {
        if raw.is_empty() || raw.contains('\0') || raw.contains("://") {
            return false;
        }
        let normalized = raw.replace('\\', "/");
        let p = Path::new(&normalized);
        if p.is_absolute() {
            return false;
        }
        let mut cur = base.to_path_buf();
        for comp in p.components() {
            match comp {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => return true,
                std::path::Component::Normal(seg) => {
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

    fn collect_scalar_or_array_strings(val: &Value, out: &mut Vec<String>) {
        match val {
            Value::String(s) => out.push(s.clone()),
            Value::Array(arr) => {
                for item in arr {
                    Self::collect_scalar_or_array_strings(item, out);
                }
            }
            _ => {}
        }
    }

    fn raw_input_has_command_key(val: &Value) -> bool {
        fn walk(v: &Value, depth: usize) -> bool {
            if depth > 32 {
                return true;
            }
            match v {
                Value::Array(arr) => arr.iter().any(|item| walk(item, depth + 1)),
                Value::Object(map) => map.iter().any(|(k, child)| {
                    let norm = AcpPolicyGuard::normalize_json_key(k);
                    AcpPolicyGuard::is_acp_command_key(&norm) || walk(child, depth + 1)
                }),
                _ => false,
            }
        }
        walk(val, 0)
    }

    pub(super) fn raw_input_has_command_payload(raw: Option<&Value>) -> bool {
        match raw {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) => !s.trim().is_empty(),
            Some(Value::Array(a)) => !a.is_empty(),
            Some(Value::Bool(_) | Value::Number(_)) => true,
            Some(v @ Value::Object(_)) => Self::raw_input_has_command_key(v),
        }
    }

    pub(super) fn collect_command_strings(val: &Value, depth: usize, out: &mut Vec<String>) {
        if depth > 32 {
            return;
        }
        match val {
            Value::String(s) if depth == 0 => out.push(s.clone()),
            Value::Array(arr) => {
                for item in arr {
                    Self::collect_command_strings(item, depth + 1, out);
                }
            }
            Value::Object(map) => {
                let mut prog_parts = Vec::new();
                let mut cmd_parts = Vec::new();
                let mut arg_parts = Vec::new();
                for (k, v) in map {
                    let norm = Self::normalize_json_key(k);
                    if matches!(norm.as_str(), "program" | "executable" | "bin") {
                        Self::collect_scalar_or_array_strings(v, &mut prog_parts);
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
                        Self::collect_scalar_or_array_strings(v, &mut entry);
                        if !entry.is_empty() {
                            cmd_parts.push(entry.join(" "));
                        }
                    } else if matches!(norm.as_str(), "args" | "arguments" | "argv") {
                        Self::collect_scalar_or_array_strings(v, &mut arg_parts);
                    }
                    if Self::is_acp_command_key(&norm) {
                        if v.is_object() {
                            Self::collect_command_strings(v, depth + 1, out);
                            if !matches!(norm.as_str(), "args" | "arguments" | "argv") {
                                Self::collect_json_strings(v, out);
                            }
                        } else {
                            if v.is_array() {
                                Self::collect_command_strings(v, depth + 1, out);
                            }
                            let mut key_strs = Vec::new();
                            Self::collect_json_strings(v, &mut key_strs);
                            if key_strs.len() > 1 {
                                out.push(key_strs.join(" "));
                            }
                            out.extend(key_strs);
                        }
                    } else {
                        Self::collect_command_strings(v, depth + 1, out);
                    }
                }
                if !arg_parts.is_empty() {
                    let joined_args = arg_parts.join(" ");
                    if prog_parts.len() > 1 {
                        out.push(format!("{} {joined_args}", prog_parts.join(" ")));
                    }
                    for prog in &prog_parts {
                        out.push(format!("{prog} {joined_args}"));
                    }
                    for cmd in &cmd_parts {
                        out.push(format!("{cmd} {joined_args}"));
                    }
                }
            }
            _ => {}
        }
    }
}
