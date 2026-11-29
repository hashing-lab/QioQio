use regex::Regex;
use serde_json::Value;

use super::paths::expand_acp_shell_tokens;
use super::types::AcpPermissionRequest;

pub(super) fn contains_keyword_tokens(haystack_tokens: &[&str], keyword: &str) -> bool {
    let kw_tokens: Vec<&str> = keyword
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if kw_tokens.is_empty() || kw_tokens.len() > haystack_tokens.len() {
        return false;
    }
    haystack_tokens
        .windows(kw_tokens.len())
        .any(|window| window == kw_tokens.as_slice())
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

fn raw_input_has_execution_payload(raw_input: Option<&Value>) -> bool {
    fn walk(val: &Value, depth: usize) -> bool {
        if depth > 32 {
            return true;
        }
        match val {
            Value::Null => false,
            Value::String(s) => {
                let lower = s.to_ascii_lowercase();
                lower.contains("/proc/self/environ") || lower.contains("docker.sock")
            }
            Value::Array(arr) => arr.iter().any(|item| walk(item, depth + 1)),
            Value::Object(map) => map.iter().any(|(k, v)| {
                let norm = normalize_json_key(k);
                matches!(
                    norm.as_str(),
                    "command"
                        | "cmd"
                        | "shell"
                        | "exec"
                        | "script"
                        | "code"
                        | "patch"
                        | "diff"
                        | "edits"
                        | "content"
                        | "newcontent"
                        | "steps"
                        | "argv"
                        | "stdin"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "program"
                        | "executable"
                        | "bin"
                        | "args"
                        | "arguments"
                        | "cli"
                ) || walk(v, depth + 1)
            }),
            Value::Bool(_) | Value::Number(_) => true,
        }
    }

    match raw_input {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Bool(_) | Value::Number(_)) => true,
        Some(v @ Value::Object(_)) => walk(v, 0),
    }
}

pub(super) fn raw_input_has_command_keys(raw_input: Option<&Value>) -> bool {
    fn walk(val: &Value, depth: usize) -> bool {
        if depth > 32 {
            return true;
        }
        match val {
            Value::Array(arr) => arr.iter().any(|item| walk(item, depth + 1)),
            Value::Object(map) => map.iter().any(|(k, v)| {
                let norm = normalize_json_key(k);
                matches!(
                    norm.as_str(),
                    "command"
                        | "cmd"
                        | "shell"
                        | "exec"
                        | "script"
                        | "code"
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
                ) || walk(v, depth + 1)
            }),
            _ => false,
        }
    }

    match raw_input {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Bool(_) | Value::Number(_)) => true,
        Some(v @ Value::Object(_)) => walk(v, 0),
    }
}

pub fn is_safe_permission_request(view: &AcpPermissionRequest) -> bool {
    // Compare the declared kind case-insensitively: `Execute`, `EDIT` or ` delete` are the same
    // mutation as their canonical spelling and must hit the hard block below.
    let declared_kind = view
        .tool_kind
        .as_deref()
        .map(|k| k.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty());
    if matches!(
        declared_kind.as_deref(),
        Some("edit" | "delete" | "move" | "execute" | "fetch" | "switch_mode")
    ) {
        return false;
    }

    if has_shell_metacharacters(&view.title)
        || view
            .tool_name
            .as_deref()
            .is_some_and(has_shell_metacharacters)
    {
        return false;
    }

    if raw_input_has_execution_payload(view.raw_input.as_ref()) {
        return false;
    }

    if contains_docker_sock(view)
        || view
            .title
            .to_ascii_lowercase()
            .contains("/proc/self/environ")
        || view
            .tool_name
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains("/proc/self/environ"))
    {
        return false;
    }

    let haystack = format!(
        "{} {}",
        view.tool_name.as_deref().unwrap_or(""),
        view.title
    )
    .to_ascii_lowercase();
    let haystack_tokens: Vec<&str> = haystack
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();

    let unsafe_keywords = [
        "write",
        "edit",
        "delete",
        "remove",
        "rm",
        "exec",
        "bash",
        "shell",
        "command",
        "run",
        "patch",
        "bb_write",
        "bb_claim",
        "bb_release",
        "bb_claim_intent",
        "bb_release_intent",
        "apply_patch",
        "hashline_edit",
        "chmod",
        "chown",
        "mv",
        "cp",
        "env",
        "printenv",
        "environ",
        "mkdir",
        "rmdir",
        "touch",
        "tee",
        "curl",
        "wget",
        "nc",
        "ncat",
        "ssh",
        "scp",
        "sftp",
        "sudo",
        "su",
        "eval",
        "export",
    ];
    if unsafe_keywords
        .iter()
        .any(|kw| contains_keyword_tokens(&haystack_tokens, kw))
    {
        return false;
    }

    if matches!(declared_kind.as_deref(), Some("read" | "search")) {
        return true;
    }
    // Any other *declared* kind is neither a known mutation nor a known read: fail closed and
    // let the operator decide instead of leaning on the title keywords alone.
    if declared_kind.is_some() {
        return false;
    }

    let safe_keywords = [
        "read",
        "list",
        "search",
        "find",
        "grep",
        "rg",
        "ast",
        "bb_read",
        "bb_list",
        "inspect",
        "view",
        "glob",
        "stat",
    ];
    safe_keywords
        .iter()
        .any(|kw| contains_keyword_tokens(&haystack_tokens, kw))
}

pub(super) fn tokenize_alnum_lower(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
        .collect()
}

fn normalize_bb_tool_candidate(raw: &str) -> &str {
    let lower_trimmed = raw.trim();
    let stripped = if let Some(rest) = lower_trimmed.strip_prefix("mcp__") {
        rest.split_once("__").map_or(rest, |(_, tail)| tail)
    } else if let Some((_, tail)) = lower_trimmed.rsplit_once('/') {
        tail
    } else if let Some((_, tail)) = lower_trimmed.rsplit_once('.') {
        tail
    } else {
        lower_trimmed
    };
    stripped.strip_prefix("mcp_").unwrap_or(stripped)
}

pub(super) fn bb_tool_identity(view: &AcpPermissionRequest) -> Option<bool> {
    let cand_lower = if let Some(name) = view.tool_name.as_deref() {
        name.to_ascii_lowercase()
    } else {
        view.title.split_whitespace().next()?.to_ascii_lowercase()
    };
    let norm = normalize_bb_tool_candidate(&cand_lower);
    match norm {
        "bb_read" | "bb_list" => Some(true),
        "bb_write" | "bb_claim" | "bb_claim_intent" | "bb_release" | "bb_release_intent" => {
            Some(false)
        }
        _ => None,
    }
}

fn has_deep_forbidden_bb_key(val: &Value, depth: usize) -> Option<String> {
    if depth > 32 {
        return Some("rawInput nesting depth exceeded".to_owned());
    }
    match val {
        Value::Array(arr) => {
            for item in arr {
                if let Some(reason) = has_deep_forbidden_bb_key(item, depth + 1) {
                    return Some(reason);
                }
            }
            None
        }
        Value::Object(map) => {
            for (k, v) in map {
                let norm = normalize_json_key(k);
                if matches!(
                    norm.as_str(),
                    "command"
                        | "cmd"
                        | "shell"
                        | "exec"
                        | "script"
                        | "patch"
                        | "diff"
                        | "argv"
                        | "stdin"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "program"
                        | "executable"
                        | "bin"
                        | "args"
                        | "arguments"
                        | "cli"
                ) {
                    return Some(format!("forbidden nested key '{k}' in blackboard request"));
                }
                if let Some(reason) = has_deep_forbidden_bb_key(v, depth + 1) {
                    return Some(reason);
                }
            }
            None
        }
        _ => None,
    }
}

pub(super) fn text_has_env_dump_tokens(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("/proc/self/environ") || lower.contains("export -p") {
        return true;
    }
    expand_acp_shell_tokens(&lower).iter().any(|t| {
        matches!(
            t.as_str(),
            "printenv"
                | "env"
                | "/usr/bin/printenv"
                | "/usr/bin/env"
                | "/bin/env"
                | "/bin/printenv"
        )
    })
}

pub(super) fn validate_blackboard_request(
    view: &AcpPermissionRequest,
    high_risk_regexes: &[Regex],
) -> Result<(), String> {
    if matches!(
        view.tool_kind.as_deref(),
        Some("edit" | "delete" | "move" | "execute" | "fetch" | "switch_mode")
    ) {
        return Err(format!(
            "fail-closed denied blackboard request with disallowed tool_kind '{:?}'",
            view.tool_kind
        ));
    }
    if !view.locations.is_empty() {
        return Err("fail-closed denied blackboard request with non-empty locations".to_owned());
    }
    if contains_docker_sock(view) {
        return Err("fail-closed denied docker.sock access in blackboard request".to_owned());
    }
    if has_shell_metacharacters(&view.title)
        || view
            .tool_name
            .as_deref()
            .is_some_and(has_shell_metacharacters)
    {
        return Err(format!(
            "fail-closed denied shell metacharacters in blackboard request '{}'",
            view.title
        ));
    }
    if high_risk_regexes.iter().any(|re| {
        re.is_match(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(|name| re.is_match(name))
    }) {
        return Err(format!(
            "fail-closed denied high-risk pattern in blackboard request '{}'",
            view.title
        ));
    }
    if text_has_env_dump_tokens(&view.title)
        || view
            .tool_name
            .as_deref()
            .is_some_and(text_has_env_dump_tokens)
    {
        return Err(format!(
            "fail-closed denied env-dump tokens in blackboard request '{}'",
            view.title
        ));
    }

    if let Some(raw) = &view.raw_input {
        let Value::Object(map) = raw else {
            if matches!(raw, Value::Null) {
                return Ok(());
            }
            return Err("fail-closed denied non-object rawInput in blackboard request".to_owned());
        };
        for k in map.keys() {
            let norm = normalize_json_key(k);
            if matches!(
                norm.as_str(),
                "path"
                    | "file"
                    | "filepath"
                    | "target"
                    | "targetpath"
                    | "oldpath"
                    | "newpath"
                    | "dir"
                    | "dirpath"
                    | "directory"
                    | "cwd"
                    | "cwdpath"
                    | "workdir"
                    | "workingdir"
                    | "workingdirectory"
                    | "root"
                    | "rootpath"
                    | "from"
                    | "to"
                    | "paths"
                    | "files"
                    | "filepaths"
                    | "targets"
                    | "targetpaths"
                    | "locations"
                    | "source"
                    | "sourcepath"
                    | "sources"
                    | "src"
                    | "srcpath"
                    | "destination"
                    | "destinations"
                    | "dest"
                    | "dst"
                    | "dstpath"
                    | "targetfile"
                    | "targetfiles"
                    | "sourcefile"
                    | "sourcefiles"
                    | "srcfile"
                    | "srcfiles"
                    | "destfile"
                    | "destfiles"
                    | "dstfile"
                    | "dstfiles"
                    | "destinationfile"
                    | "destinationfiles"
                    | "oldfile"
                    | "newfile"
                    | "inputfile"
                    | "outputfile"
                    | "relpath"
                    | "relpaths"
                    | "relativepath"
                    | "relativepaths"
                    | "fspath"
                    | "localpath"
                    | "filepathuri"
                    | "fileuri"
                    | "fileuris"
                    | "pathuri"
                    | "symlinktarget"
                    | "uri"
                    | "uris"
                    | "url"
                    | "urls"
                    | "patch"
                    | "diff"
                    | "command"
                    | "cmd"
                    | "shell"
                    | "exec"
                    | "script"
                    | "code"
                    | "edits"
                    | "argv"
                    | "stdin"
                    | "commandline"
                    | "shellcommand"
                    | "runcommand"
                    | "program"
                    | "executable"
                    | "bin"
                    | "args"
                    | "arguments"
                    | "cli"
            ) {
                return Err(format!(
                    "fail-closed denied smuggled top-level key '{k}' in blackboard request"
                ));
            }
        }
        if let Some(reason) = has_deep_forbidden_bb_key(raw, 0) {
            return Err(format!("fail-closed {reason}"));
        }
    }
    Ok(())
}

pub(super) fn collect_value_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                collect_value_strings(item, out);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_value_strings(v, out);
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
        collect_value_strings(raw, &mut strings);
        if strings
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("docker.sock"))
        {
            return true;
        }
    }
    false
}

