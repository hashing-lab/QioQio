use std::path::Path;

use globset::GlobSet;
use serde_json::Value;

use super::paths::{
    expand_acp_shell_tokens, extract_embedded_file_uris, has_existing_symlink_prefix, is_file_uri,
    normalize_file_uri_or_path,
};
use super::safety::normalize_json_key;
use super::types::AcpPermissionRequest;

fn extract_patch_header_paths(patch: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in patch.lines() {
        let trimmed_start = line.trim_start();
        if let Some(raw) = line.strip_prefix("--- ").or_else(|| line.strip_prefix("+++ ")) {
            let trimmed = raw.split('\t').next().unwrap_or(raw).trim();
            if trimmed == "/dev/null" {
                continue;
            }
            let unquoted = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(trimmed);
            let stripped = unquoted
                .strip_prefix("a/")
                .or_else(|| unquoted.strip_prefix("b/"))
                .unwrap_or(unquoted);
            if !stripped.is_empty()
                && let Some(norm) = normalize_file_uri_or_path(stripped)
            {
                out.push(norm);
            }
        } else if let Some(rest) = trimmed_start
            .strip_prefix("*** Update File: ")
            .or_else(|| trimmed_start.strip_prefix("*** Add File: "))
            .or_else(|| trimmed_start.strip_prefix("*** Delete File: "))
            .or_else(|| trimmed_start.strip_prefix("*** Move to: "))
        {
            let trimmed = rest.split('\t').next().unwrap_or(rest).trim();
            if trimmed != "/dev/null" && !trimmed.is_empty() {
                let unquoted = trimmed
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(trimmed);
                if !unquoted.is_empty()
                    && let Some(norm) = normalize_file_uri_or_path(unquoted)
                {
                    out.push(norm);
                }
            }
        }
    }
    out
}

fn is_acp_single_path_key(norm_key: &str) -> bool {
    matches!(
        norm_key,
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
            | "sourcepath"
            | "src"
            | "srcpath"
            | "destination"
            | "dest"
            | "dst"
            | "dstpath"
            | "filename"
            | "output"
            | "outputpath"
            | "inputpath"
            | "location"
            | "base"
            | "basedir"
            | "basepath"
            | "symlink"
            | "link"
            | "linktarget"
            | "targetfile"
            | "sourcefile"
            | "srcfile"
            | "destfile"
            | "dstfile"
            | "destinationfile"
            | "oldfile"
            | "newfile"
            | "inputfile"
            | "outputfile"
            | "relpath"
            | "relativepath"
            | "fspath"
            | "localpath"
            | "filepathuri"
            | "fileuri"
            | "pathuri"
            | "symlinktarget"
    )
}

fn is_acp_multi_path_key(norm_key: &str) -> bool {
    matches!(
        norm_key,
        "paths"
            | "files"
            | "filepaths"
            | "targets"
            | "targetpaths"
            | "locations"
            | "sources"
            | "destinations"
            | "targetfiles"
            | "sourcefiles"
            | "destfiles"
            | "destinationfiles"
            | "relpaths"
            | "relativepaths"
            | "fileuris"
    )
}

pub(super) fn is_acp_command_key(norm_key: &str) -> bool {
    matches!(
        norm_key,
        "command"
            | "cmd"
            | "shell"
            | "script"
            | "code"
            | "exec"
            | "commandline"
            | "shellcommand"
            | "runcommand"
            | "program"
            | "executable"
            | "bin"
            | "args"
            | "arguments"
            | "cli"
            | "argv"
    )
}

fn is_acp_prose_or_meta_key(norm_key: &str) -> bool {
    matches!(
        norm_key,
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

pub(super) fn collect_acp_candidate_paths(
    view: &AcpPermissionRequest,
    workspace_root: &Path,
    sensitive_globset: &GlobSet,
) -> Vec<String> {
    let mut out = Vec::new();
    let push_norm_path = |raw: &str, out: &mut Vec<String>| {
        if let Some(normalized) = normalize_file_uri_or_path(raw)
            && !normalized.is_empty()
        {
            out.push(normalized);
        }
    };

    for loc in &view.locations {
        let s = loc.to_string_lossy();
        let embedded_uris = extract_embedded_file_uris(&s);
        for uri in &embedded_uris {
            push_norm_path(uri, &mut out);
        }
        if embedded_uris.is_empty() || !is_file_uri(&s) {
            push_norm_path(&s, &mut out);
        }
    }

    let push_token_if_path = |tok: &str, out: &mut Vec<String>| {
        let embedded_uris = extract_embedded_file_uris(tok);
        if !embedded_uris.is_empty() {
            for uri in embedded_uris {
                push_norm_path(uri, out);
            }
            return;
        }
        if is_file_uri(tok) {
            push_norm_path(tok, out);
            return;
        }
        let candidate = match tok.split_once('=') {
            Some((lhs, rhs)) if !lhs.contains(['/', '\\', '?', '#']) => rhs,
            _ => tok,
        }
        .trim();
        if candidate.is_empty() {
            return;
        }
        if candidate.contains("://") || candidate.starts_with('-') {
            return;
        }
        let cand_path = Path::new(candidate);
        let work_candidate = if cand_path.is_absolute() {
            cand_path.to_path_buf()
        } else {
            workspace_root.join(cand_path)
        };
        if candidate.contains('/')
            || candidate.contains('\\')
            || candidate.contains("..")
            || candidate.starts_with('.')
            || candidate.contains(".env")
            || sensitive_globset.is_match(cand_path)
            || sensitive_globset.is_match(cand_path.file_name().unwrap_or_default())
            || work_candidate.symlink_metadata().is_ok()
            || has_existing_symlink_prefix(workspace_root, candidate)
        {
            out.push(candidate.to_owned());
        }
    };

    #[derive(Clone, Copy)]
    enum AcpKeyCtx {
        Root,
        PathLike,
        CommandLike,
        UriOrUrl,
        ProseOrMeta,
        Other,
    }

    struct AcpWalkCtx<'a> {
        tool_is_patch: bool,
        workspace_root: &'a Path,
        push_token_if_path: &'a dyn Fn(&str, &mut Vec<String>),
        push_norm_path: &'a dyn Fn(&str, &mut Vec<String>),
        sensitive_globset: &'a GlobSet,
    }

    fn walk_raw(
        ctx: &AcpWalkCtx<'_>,
        val: &Value,
        key_ctx: AcpKeyCtx,
        depth: usize,
        out: &mut Vec<String>,
    ) {
        if depth > 32 {
            out.push("..".to_owned());
            return;
        }
        match val {
            Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return;
                }
                match key_ctx {
                    AcpKeyCtx::PathLike => {
                        let embedded_uris = extract_embedded_file_uris(trimmed);
                        for uri in &embedded_uris {
                            (ctx.push_norm_path)(uri, out);
                        }
                        if embedded_uris.is_empty() || !is_file_uri(trimmed) {
                            (ctx.push_norm_path)(trimmed, out);
                        }
                    }
                    AcpKeyCtx::CommandLike => {
                        for tok in expand_acp_shell_tokens(trimmed) {
                            (ctx.push_token_if_path)(&tok, out);
                        }
                    }
                    AcpKeyCtx::UriOrUrl => {
                        let embedded_uris = extract_embedded_file_uris(trimmed);
                        if !embedded_uris.is_empty() {
                            for uri in &embedded_uris {
                                (ctx.push_norm_path)(uri, out);
                            }
                            if !is_file_uri(trimmed) || trimmed.contains(char::is_whitespace) {
                                for tok in expand_acp_shell_tokens(trimmed) {
                                    (ctx.push_token_if_path)(&tok, out);
                                }
                            }
                        } else if is_file_uri(trimmed) || !trimmed.contains("://") {
                            (ctx.push_norm_path)(trimmed, out);
                        }
                    }
                    AcpKeyCtx::ProseOrMeta => {}
                    AcpKeyCtx::Root => {
                        for tok in expand_acp_shell_tokens(trimmed) {
                            (ctx.push_token_if_path)(&tok, out);
                        }
                    }
                    AcpKeyCtx::Other => {
                        if trimmed.contains("$(") || trimmed.contains('`') {
                            for tok in expand_acp_shell_tokens(trimmed) {
                                (ctx.push_token_if_path)(&tok, out);
                            }
                        } else {
                            let embedded_uris = extract_embedded_file_uris(trimmed);
                            if !embedded_uris.is_empty() {
                                for uri in &embedded_uris {
                                    (ctx.push_norm_path)(uri, out);
                                }
                                if !is_file_uri(trimmed) || trimmed.contains(char::is_whitespace) {
                                    for tok in expand_acp_shell_tokens(trimmed) {
                                        (ctx.push_token_if_path)(&tok, out);
                                    }
                                }
                            } else if is_file_uri(trimmed) {
                                (ctx.push_norm_path)(trimmed, out);
                            } else if !trimmed.contains("://") {
                                let cand_path = Path::new(trimmed);
                                if trimmed.contains("..")
                                    || trimmed.starts_with('/')
                                    || trimmed.starts_with("~/")
                                    || trimmed.starts_with("./")
                                    || trimmed.starts_with(".\\")
                                    || ctx.sensitive_globset.is_match(cand_path)
                                    || ctx
                                        .sensitive_globset
                                        .is_match(cand_path.file_name().unwrap_or_default())
                                    || has_existing_symlink_prefix(ctx.workspace_root, trimmed)
                                {
                                    out.push(trimmed.to_owned());
                                }
                            }
                        }
                    }
                }
            }
            Value::Array(arr) => {
                let elem_ctx = match key_ctx {
                    AcpKeyCtx::PathLike => AcpKeyCtx::PathLike,
                    AcpKeyCtx::CommandLike => AcpKeyCtx::CommandLike,
                    AcpKeyCtx::UriOrUrl => AcpKeyCtx::UriOrUrl,
                    AcpKeyCtx::ProseOrMeta => AcpKeyCtx::ProseOrMeta,
                    AcpKeyCtx::Root | AcpKeyCtx::Other => AcpKeyCtx::Other,
                };
                for item in arr {
                    walk_raw(ctx, item, elem_ctx, depth + 1, out);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    let norm = normalize_json_key(k);
                    if (matches!(norm.as_str(), "patch" | "diff")
                        || (ctx.tool_is_patch && norm == "content"))
                        && let Some(patch_str) = v.as_str()
                    {
                        out.extend(extract_patch_header_paths(patch_str));
                        continue;
                    }
                    if is_acp_command_key(&norm) {
                        walk_raw(ctx, v, AcpKeyCtx::CommandLike, depth + 1, out);
                        continue;
                    }
                    if is_acp_single_path_key(&norm) || is_acp_multi_path_key(&norm) {
                        walk_raw(ctx, v, AcpKeyCtx::PathLike, depth + 1, out);
                        continue;
                    }
                    if matches!(norm.as_str(), "uri" | "uris" | "url" | "urls") {
                        walk_raw(ctx, v, AcpKeyCtx::UriOrUrl, depth + 1, out);
                        continue;
                    }
                    if is_acp_prose_or_meta_key(&norm) {
                        walk_raw(ctx, v, AcpKeyCtx::ProseOrMeta, depth + 1, out);
                        continue;
                    }
                    walk_raw(ctx, v, AcpKeyCtx::Other, depth + 1, out);
                }
            }
            _ => {}
        }
    }

    let tool_is_patch = view
        .tool_name
        .as_deref()
        .is_some_and(|n| n.to_ascii_lowercase().contains("patch"))
        || view.title.to_ascii_lowercase().contains("patch");

    if let Some(raw) = &view.raw_input {
        let walk_ctx = AcpWalkCtx {
            tool_is_patch,
            workspace_root,
            push_token_if_path: &push_token_if_path,
            push_norm_path: &push_norm_path,
            sensitive_globset,
        };
        walk_raw(&walk_ctx, raw, AcpKeyCtx::Root, 0, &mut out);
    }

    for tok in expand_acp_shell_tokens(&view.title) {
        push_token_if_path(&tok, &mut out);
    }

    out
}
