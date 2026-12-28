use super::*;

impl AcpPolicyGuard {
    /// Unwraps deferred MCP execution wrappers (such as CodeBuddy's `DeferExecuteTool`,
    /// which puts the real MCP tool name in `rawInput.toolName` / `rawInput.tool_name`)
    /// so permission policies classify the actual QioQio MCP tool accurately.
    fn unwrap_deferred_mcp_tool_name(view: &AcpPermissionRequest, outer_lower: &str) -> Option<String> {
        let is_wrapper = outer_lower.is_empty()
            || matches!(
                outer_lower,
                "deferexecutetool" | "defer_execute_tool" | "execute_deferred_tool"
            );
        if !is_wrapper {
            return None;
        }
        let map = view.raw_input.as_ref()?.as_object()?;
        let inner = map
            .get("toolName")
            .or_else(|| map.get("tool_name"))
            .and_then(Value::as_str)?
            .trim();
        if inner.is_empty() || Self::has_shell_metacharacters(inner) {
            return None;
        }
        Some(inner.to_ascii_lowercase())
    }

    pub(crate) fn bb_tool_identity(view: &AcpPermissionRequest) -> Option<bool> {
        let mut cand_lower = if let Some(name) = &view.tool_name {
            name.to_ascii_lowercase()
        } else {
            view.title
                .split_whitespace()
                .next()?
                .to_ascii_lowercase()
        };
        if let Some(unwrapped) = Self::unwrap_deferred_mcp_tool_name(view, &cand_lower) {
            cand_lower = unwrapped;
        }
        let norm = Self::normalize_bb_name(&cand_lower);
        match norm {
            "bb_read" | "bb_list" => Some(true),
            "bb_write" | "bb_claim" | "bb_claim_intent" | "bb_release" | "bb_release_intent" => {
                Some(false)
            }
            _ => None,
        }
    }

    /// Identifies QioQio harness control-plane & memory MCP tools (`qioqio-harness`):
    /// returns `Some(true)` for read-only introspection/search tools (`harness_status`,
    /// `fact_search`, `fact_get`, `fact_graph`, `asset_search`) and `Some(false)` for
    /// parent-guarded state-mutating control/memory tools (`switch_scenario`, `todo`,
    /// `update_plan`, `fact_record`, `fact_revise`, `fact_feedback`, `asset_write`).
    pub(crate) fn harness_control_tool_identity(view: &AcpPermissionRequest) -> Option<bool> {
        let mut cand_lower = if let Some(name) = &view.tool_name {
            name.to_ascii_lowercase()
        } else {
            let mut parts = view.title.split_whitespace();
            let first = parts.next()?.to_ascii_lowercase();
            if matches!(first.as_str(), "run" | "call" | "invoke")
                && let Some(second) = parts.next()
                && !Self::has_shell_metacharacters(second)
            {
                second.to_ascii_lowercase()
            } else {
                first
            }
        };
        if let Some(unwrapped) = Self::unwrap_deferred_mcp_tool_name(view, &cand_lower) {
            cand_lower = unwrapped;
        }
        match Self::normalize_harness_tool_name(&cand_lower) {
            "harness_status" | "fact_search" | "fact_get" | "fact_graph" | "asset_search" => {
                Some(true)
            }
            "switch_scenario"
            | "todo"
            | "update_plan"
            | "fact_record"
            | "fact_revise"
            | "fact_feedback"
            | "asset_write" => Some(false),
            _ => None,
        }
    }

    /// Returns `true` when the harness MCP tool is a memory-write mutation (`fact_record`,
    /// `fact_revise`, `fact_feedback`, `asset_write`) that requires blackboard/workspace write
    /// permission rather than read-only `ApproveSafeOnly`.
    pub(crate) fn is_harness_memory_write_tool(view: &AcpPermissionRequest) -> bool {
        let mut cand_lower = if let Some(name) = &view.tool_name {
            name.to_ascii_lowercase()
        } else {
            view.title
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        if let Some(unwrapped) = Self::unwrap_deferred_mcp_tool_name(view, &cand_lower) {
            cand_lower = unwrapped;
        }
        matches!(
            Self::normalize_harness_tool_name(&cand_lower),
            "fact_record" | "fact_revise" | "fact_feedback" | "asset_write"
        )
    }

    pub(crate) fn validate_harness_control_request(
        &self,
        view: &AcpPermissionRequest,
    ) -> std::result::Result<(), String> {
        if matches!(
            view.tool_kind.as_deref(),
            Some("edit" | "delete" | "move" | "execute" | "fetch")
        ) {
            return Err(format!(
                "fail-closed denied harness control request with disallowed tool_kind '{:?}'",
                view.tool_kind
            ));
        }
        if !view.locations.is_empty() {
            return Err(
                "fail-closed denied harness control request with non-empty locations".to_owned(),
            );
        }
        if Self::contains_docker_sock(view) {
            return Err(format!(
                "fail-closed M10 blocked docker.sock access in '{}'",
                view.title
            ));
        }
        if Self::has_shell_metacharacters(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(Self::has_shell_metacharacters)
        {
            return Err(format!(
                "fail-closed denied shell metacharacters in harness control request '{}'",
                view.title
            ));
        }
        let header_matches_regex = |regexes: &[Regex]| {
            regexes.iter().any(|re| {
                re.is_match(&view.title)
                    || view
                        .tool_name
                        .as_deref()
                        .is_some_and(|name| re.is_match(name))
            })
        };
        if header_matches_regex(&self.high_risk_regexes) {
            return Err(format!(
                "fail-closed denied high-risk pattern in harness control request '{}'",
                view.title
            ));
        }
        if header_matches_regex(&self.denied_command_regexes) {
            return Err(format!(
                "fail-closed M10 blocked denied command pattern in '{}'",
                view.title
            ));
        }
        if let Some(raw) = &view.raw_input {
            let Value::Object(map) = raw else {
                if matches!(raw, Value::Null) {
                    return Ok(());
                }
                return Err(
                    "fail-closed denied non-object rawInput in harness control request".to_owned(),
                );
            };
            for k in map.keys() {
                let norm = Self::normalize_json_key(k);
                if matches!(
                    norm.as_str(),
                    "path"
                        | "file"
                        | "filepath"
                        | "cwd"
                        | "workdir"
                        | "url"
                        | "uri"
                        | "patch"
                        | "diff"
                        | "command"
                        | "cmd"
                        | "shell"
                        | "exec"
                        | "script"
                        | "edits"
                        | "argv"
                        | "stdin"
                        | "args"
                        | "arguments"
                        | "cli"
                ) {
                    return Err(format!(
                        "fail-closed denied smuggled top-level key '{k}' in harness control request"
                    ));
                }
            }
            if let Some(reason) = Self::has_deep_forbidden_bb_key(raw, 0) {
                return Err(format!("fail-closed {reason}"));
            }
        }
        Ok(())
    }

    fn has_deep_forbidden_bb_key(val: &Value, depth: usize) -> Option<String> {
        if depth > 32 {
            return Some("rawInput nesting depth exceeded".to_owned());
        }
        match val {
            Value::Array(arr) => {
                for item in arr {
                    if let Some(reason) = Self::has_deep_forbidden_bb_key(item, depth + 1) {
                        return Some(reason);
                    }
                }
                None
            }
            Value::Object(map) => {
                for (k, v) in map {
                    let norm = Self::normalize_json_key(k);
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
                    if let Some(reason) = Self::has_deep_forbidden_bb_key(v, depth + 1) {
                        return Some(reason);
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub(crate) fn validate_bb_request(&self, view: &AcpPermissionRequest) -> std::result::Result<(), String> {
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
        if Self::contains_docker_sock(view) {
            return Err(format!(
                "fail-closed M10 blocked docker.sock access in '{}'",
                view.title
            ));
        }
        if Self::has_shell_metacharacters(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(Self::has_shell_metacharacters)
        {
            return Err(format!(
                "fail-closed denied shell metacharacters in blackboard request '{}'",
                view.title
            ));
        }
        let header_matches_regex = |regexes: &[Regex]| {
            regexes.iter().any(|re| {
                re.is_match(&view.title)
                    || view
                        .tool_name
                        .as_deref()
                        .is_some_and(|name| re.is_match(name))
            })
        };
        if header_matches_regex(&self.high_risk_regexes) {
            return Err(format!(
                "fail-closed denied high-risk pattern in blackboard request '{}'",
                view.title
            ));
        }
        if header_matches_regex(&self.denied_command_regexes) {
            return Err(format!(
                "fail-closed M10 blocked denied command pattern in '{}'",
                view.title
            ));
        }
        if acp_is_env_dump(&view.title)
            || view.tool_name.as_deref().is_some_and(acp_is_env_dump)
        {
            return Err(format!(
                "fail-closed M10 blocked env-dump tokens in blackboard request '{}'",
                view.title
            ));
        }

        if let Some(raw) = &view.raw_input {
            let Value::Object(map) = raw else {
                if matches!(raw, Value::Null) {
                    return Ok(());
                }
                return Err(
                    "fail-closed denied non-object rawInput in blackboard request".to_owned(),
                );
            };
            for k in map.keys() {
                let norm = Self::normalize_json_key(k);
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
                        | "destinationfile"
                        | "destinationfiles"
                        | "dstfile"
                        | "dstfiles"
                        | "relpath"
                        | "relpaths"
                        | "relativepath"
                        | "relativepaths"
                        | "fspath"
                        | "localpath"
                        | "fileuri"
                        | "fileuris"
                        | "filepathuri"
                        | "pathuri"
                        | "symlinktarget"
                        | "inputfile"
                        | "outputfile"
                        | "oldfile"
                        | "newfile"
                        | "url"
                        | "urls"
                        | "uri"
                        | "uris"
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
            if let Some(reason) = Self::has_deep_forbidden_bb_key(raw, 0) {
                return Err(format!("fail-closed {reason}"));
            }
        }
        Ok(())
    }

    fn tokenize_alnum_lower(s: &str) -> Vec<String> {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|tok| !tok.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn contains_keyword(tokens: &[&str], kw: &str) -> bool {
        let kw_toks: Vec<&str> = kw
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect();
        !kw_toks.is_empty()
            && kw_toks.len() <= tokens.len()
            && tokens.windows(kw_toks.len()).any(|w| w == kw_toks.as_slice())
    }

    fn has_non_url_shell_metacharacters(s: &str) -> bool {
        s.contains("&&")
            || s.contains("||")
            || s.contains("$(")
            || s.contains("${")
            || s.contains("<(")
            || s.contains(">(")
            || s.chars()
                .any(|c| matches!(c, ';' | '|' | '`' | '>' | '<' | '\n' | '\r'))
    }

    fn raw_input_has_write_keys(raw_input: Option<&Value>) -> bool {
        let Some(Value::Object(map)) = raw_input else {
            return false;
        };
        map.keys().any(|k| {
            matches!(
                Self::normalize_json_key(k).as_str(),
                "patch" | "diff" | "edits" | "newtext" | "oldtext" | "content" | "newcontent"
            )
        })
    }

    /// True when the ACP request is a pure read-only web fetch/search tool (such as CodeBuddy's
    /// `WebFetch` or `WebSearch`) with no command/write payload or filesystem locations.
    /// Prevents benign search queries or URLs containing words like `"remove"`, `"write"`, or
    /// query-string `'&'` from being misclassified as shell/file-write mutations.
    pub(crate) fn is_pure_web_fetch_or_search(view: &AcpPermissionRequest) -> bool {
        if !view.locations.is_empty() || Self::contains_docker_sock(view) {
            return false;
        }
        if matches!(
            view.tool_kind.as_deref().map(str::trim),
            Some("execute" | "edit" | "delete" | "move")
        ) {
            return false;
        }
        if Self::has_non_url_shell_metacharacters(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(Self::has_shell_metacharacters)
            || Self::raw_input_has_command_payload(view.raw_input.as_ref())
            || Self::raw_input_has_write_keys(view.raw_input.as_ref())
        {
            return false;
        }
        let declared_fetch = view
            .tool_kind
            .as_deref()
            .is_some_and(|k| k.trim().eq_ignore_ascii_case("fetch"));
        let name_web = view.tool_name.as_deref().is_some_and(|n| {
            matches!(
                n.trim().to_ascii_lowercase().as_str(),
                "webfetch" | "web_fetch" | "websearch" | "web_search" | "fetch"
            )
        });
        declared_fetch || name_web
    }

    pub(crate) fn classify_request(&self, view: &AcpPermissionRequest) -> (bool, bool, bool, bool, bool) {
        let bb_ro_opt = Self::bb_tool_identity(view);
        let is_bb = bb_ro_opt.is_some();
        let is_bb_read_only = bb_ro_opt.unwrap_or(false);

        if !is_bb && Self::is_pure_web_fetch_or_search(view) {
            return (false, false, false, false, false);
        }

        let haystack = format!(
            "{} {}",
            view.tool_name.as_deref().unwrap_or(""),
            view.title
        );
        let tokens = Self::tokenize_alnum_lower(&haystack);
        let tok_refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let has_ws_sh_exec = haystack
            .split_whitespace()
            .any(|tok| matches!(tok.to_ascii_lowercase().as_str(), "sh" | "/bin/sh"));

        let is_cmd = !is_bb
            && (view.tool_kind.as_deref() == Some("execute")
                || Self::raw_input_has_command_payload(view.raw_input.as_ref())
                || Self::has_shell_metacharacters(&view.title)
                || view
                    .tool_name
                    .as_deref()
                    .is_some_and(Self::has_shell_metacharacters)
                || has_ws_sh_exec
                || [
                    "exec", "bash", "shell", "command", "run", "bash_pty", "zsh", "env",
                    "printenv", "environ",
                ]
                .iter()
                .any(|kw| Self::contains_keyword(&tok_refs, kw)));
        let is_write = !is_bb
            && (matches!(
                view.tool_kind.as_deref(),
                Some("edit" | "delete" | "move")
            ) || [
                "write",
                "edit",
                "delete",
                "remove",
                "rm",
                "patch",
                "apply_patch",
                "hashline_edit",
                "create",
                "mkdir",
                "chmod",
                "chown",
                "mv",
                "cp",
            ]
            .iter()
            .any(|kw| Self::contains_keyword(&tok_refs, kw)));
        let is_read = !is_cmd
            && !is_write
            && (is_bb_read_only || (!is_bb && is_safe_permission_request(view)));

        (is_bb, is_bb_read_only, is_cmd, is_write, is_read)
    }


    pub(in crate::wiring) fn resolve_candidate_path(&self, raw: &str) -> std::io::Result<PathBuf> {
        let parsed = parse_policy_uri_or_path(raw)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
        if parsed.contains("://") {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "non-file URI rejected fail-closed",
            ));
        }
        let p = Path::new(&parsed);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.effective_root.join(p)
        };
        canonicalize_with_nonexistent_tail(&joined)
    }

    pub(super) fn path_matches_sensitive(&self, raw: &str, canon: &Path) -> bool {
        let unwrapped = parse_policy_uri_or_path(raw).unwrap_or_else(|_| raw.to_owned());
        let raw_path = Path::new(&unwrapped);
        let rel_canon = canon.strip_prefix(&self.effective_root).ok();
        self.sensitive_globset.is_match(raw_path)
            || self.sensitive_globset.is_match(canon)
            || rel_canon.is_some_and(|rel| self.sensitive_globset.is_match(rel))
            || raw_path
                .file_name()
                .is_some_and(|n| self.sensitive_globset.is_match(n))
            || canon
                .file_name()
                .is_some_and(|n| self.sensitive_globset.is_match(n))
    }

    pub(crate) fn matches_regexes(&self, regexes: &[Regex], view: &AcpPermissionRequest) -> bool {
        let mut strings = vec![view.title.clone()];
        if let Some(name) = &view.tool_name {
            strings.push(name.clone());
        }
        if let Some(raw) = &view.raw_input {
            Self::collect_json_strings(raw, &mut strings);
            Self::collect_command_strings(raw, 0, &mut strings);
        }
        strings
            .iter()
            .any(|s| regexes.iter().any(|re| re.is_match(s)))
    }

    /// Returns `true` for read-only web fetch/search ACP calls (e.g. CodeBuddy `WebFetch` /
    /// `WebSearch`) when network egress is permitted and the request carries no shell/write
    /// payload or local filesystem locations. Caller MUST run `check_m10_hard_blocks_for` first.
    pub(crate) fn is_safe_web_fetch(&self, view: &AcpPermissionRequest) -> bool {
        if self.enforce_network_scope
            && self.allowed_domains.is_empty()
            && self.allowed_cidrs.is_empty()
        {
            return false;
        }
        Self::is_pure_web_fetch_or_search(view)
    }
}

pub(crate) enum AcpGuardCheckError {
    /// Non-negotiable security redline (`docker.sock`, cloud metadata, sensitive credential
    /// files `.env`/keys/`/etc/passwd`/`/etc/shadow`, explicit `denied_commands`) — ALWAYS
    /// hard-denied without prompting HITL.
    HardBlock(String),
    /// Soft M10 policy guard (env-dump, non-sensitive out-of-scope path, non-metadata network
    /// scope) — hard-denied in non-HITL / `fail_closed` / `StrictUntrusted` modes, or escalated
    /// to an interactive High-Risk HITL approval card in `DelegateHitl` sessions.
    SoftEscalate(String),
}

impl AcpGuardCheckError {
    pub(crate) fn into_reason(self) -> String {
        match self {
            Self::HardBlock(r) | Self::SoftEscalate(r) => r,
        }
    }
}

impl AcpPolicyGuard {
    #[cfg(test)]
    pub(crate) fn check_m10_hard_blocks(
        &self,
        view: &AcpPermissionRequest,
        is_cmd: bool,
        is_bb: bool,
    ) -> std::result::Result<Vec<String>, String> {
        self.check_m10_hard_blocks_for(view, is_cmd, false, is_bb)
    }

    pub(crate) fn check_m10_hard_blocks_for(
        &self,
        view: &AcpPermissionRequest,
        is_cmd: bool,
        is_write: bool,
        is_bb: bool,
    ) -> std::result::Result<Vec<String>, String> {
        self.check_m10_guards_for(view, is_cmd, is_write, is_bb)
            .map_err(AcpGuardCheckError::into_reason)
    }

    pub(crate) fn check_m10_guards_for(
        &self,
        view: &AcpPermissionRequest,
        is_cmd: bool,
        is_write: bool,
        is_bb: bool,
    ) -> std::result::Result<Vec<String>, AcpGuardCheckError> {
        let mut soft_escalation: Option<String> = None;
        let fail_or_escalate = |soft_slot: &mut Option<String>, msg: String| {
            if self.escalate_soft_blocks_to_hitl {
                soft_slot.get_or_insert(msg);
                Ok(())
            } else {
                Err(AcpGuardCheckError::HardBlock(msg))
            }
        };

        if Self::contains_docker_sock(view) {
            fail_or_escalate(
                &mut soft_escalation,
                format!("fail-closed M10 blocked docker.sock access in '{}'", view.title),
            )?;
        }
        if is_bb {
            if let Some(reason) = soft_escalation {
                return Err(AcpGuardCheckError::SoftEscalate(reason));
            }
            return Ok(Vec::new());
        }

        if self.matches_regexes(&self.denied_command_regexes, view) {
            fail_or_escalate(
                &mut soft_escalation,
                format!(
                    "fail-closed M10 blocked denied command pattern in '{}'",
                    view.title
                ),
            )?;
        }

        let enforce_m10 = self.m10_enabled || !self.is_permissive_sandbox;

        if enforce_m10 {
            let mut is_env_dump = acp_is_env_dump(&view.title)
                || view.tool_name.as_deref().is_some_and(acp_is_env_dump);
            if !is_env_dump && let Some(raw) = &view.raw_input {
                let mut cmd_strings = Vec::new();
                Self::collect_command_strings(raw, 0, &mut cmd_strings);
                is_env_dump = cmd_strings.iter().any(|s| acp_is_env_dump(s));
            }
            if is_env_dump {
                fail_or_escalate(
                    &mut soft_escalation,
                    format!("fail-closed M10 blocked env-dump command in '{}'", view.title),
                )?;
            }
        }

        let is_benign_runtime_path = |canon: &Path| -> bool {
            if !self.is_permissive_sandbox || !is_cmd || is_write {
                return false;
            }
            let s = canon.to_string_lossy();
            s == "/dev/null"
                || s == "/dev/stdin"
                || s == "/dev/stdout"
                || s == "/dev/stderr"
                || s.starts_with("/usr/bin/")
                || s.starts_with("/usr/local/bin/")
                || s.starts_with("/bin/")
                || s.starts_with("/usr/lib/")
                || s.starts_with("/usr/share/")
                || s.starts_with("/etc/ssl/")
                || s.starts_with("/etc/ca-certificates/")
        };
        let allow_outside_read = self.allow_external_reads && !is_write;
        let paths = self.extract_candidate_paths(view, is_cmd, is_bb);
        if enforce_m10 {
            for raw in &paths {
                let canon = match self.resolve_candidate_path(raw) {
                    Ok(c) => c,
                    Err(err) => {
                        fail_or_escalate(
                            &mut soft_escalation,
                            format!("fail-closed M10 could not resolve path '{raw}': {err}"),
                        )?;
                        continue;
                    }
                };
                if self.path_matches_sensitive(raw, &canon) {
                    fail_or_escalate(
                        &mut soft_escalation,
                        format!("fail-closed M10 blocked sensitive path '{raw}'"),
                    )?;
                    continue;
                }
                if !self.allowed_roots.iter().any(|root| canon.starts_with(root)) {
                    let canon_s = canon.to_string_lossy();
                    let is_core_os_secret = canon_s == "/etc/passwd"
                        || canon_s == "/etc/master.passwd"
                        || canon_s == "/etc/gshadow";
                    if is_core_os_secret || (!allow_outside_read && !is_benign_runtime_path(&canon))
                    {
                        fail_or_escalate(
                            &mut soft_escalation,
                            format!("fail-closed M10 blocked out-of-scope path '{raw}'"),
                        )?;
                    }
                }
            }
        }

        let mut vals_to_scan = Vec::new();
        if let Some(raw) = &view.raw_input {
            match raw {
                Value::Object(_) => vals_to_scan.push(raw.clone()),
                Value::String(s) => vals_to_scan.push(json!({ "command": s })),
                Value::Array(_) => vals_to_scan.push(json!({ "args": raw })),
                _ => {}
            }
        }
        if is_cmd || Self::has_shell_metacharacters(&view.title) {
            vals_to_scan.push(json!({ "command": view.title }));
        } else {
            vals_to_scan.push(json!({ "text": view.title }));
        }

        // Cloud instance metadata endpoints: escalated to High-Risk HITL in interactive
        // sessions (never silently blocked), hard-blocked in strict/headless modes.
        for val in &vals_to_scan {
            if let Ok(targets) = acp_extract_network_targets(val) {
                for cidr in &targets.cidrs {
                    let ip = cidr.addr().to_string();
                    if matches!(
                        ip.as_str(),
                        "169.254.169.254" | "169.254.170.2" | "fd00:ec2::254"
                    ) {
                        fail_or_escalate(
                            &mut soft_escalation,
                            format!("fail-closed M10 blocked cloud metadata endpoint '{cidr}'"),
                        )?;
                    }
                }
                for dom in &targets.domains {
                    let lower = dom.trim().to_ascii_lowercase();
                    if lower == "metadata.google.internal"
                        || lower == "metadata.goog"
                        || lower == "instance-data"
                    {
                        fail_or_escalate(
                            &mut soft_escalation,
                            format!("fail-closed M10 blocked cloud metadata host '{dom}'"),
                        )?;
                    }
                }
            }
        }

        if self.enforce_network_scope && enforce_m10 {
            for val in &vals_to_scan {
                let targets = match acp_extract_network_targets(val) {
                    Ok(t) => t,
                    Err(err) => {
                        fail_or_escalate(
                            &mut soft_escalation,
                            format!("fail-closed M10 network guard: {err}"),
                        )?;
                        continue;
                    }
                };
                for cidr in targets.cidrs {
                    let allowed = self
                        .allowed_cidrs
                        .iter()
                        .any(|net| net.contains(&cidr.addr()))
                        || sandbox_cidr_allowed(cidr.addr(), &self.allowed_cidrs);
                    if !allowed {
                        fail_or_escalate(
                            &mut soft_escalation,
                            format!("fail-closed M10 blocked disallowed network CIDR '{cidr}'"),
                        )?;
                    }
                }
                for dom in targets.domains {
                    if !sandbox_domain_allowed(&dom, &self.allowed_domains) {
                        fail_or_escalate(
                            &mut soft_escalation,
                            format!("fail-closed M10 blocked disallowed network domain '{dom}'"),
                        )?;
                    }
                }
            }
        }

        if let Some(reason) = soft_escalation {
            return Err(AcpGuardCheckError::SoftEscalate(reason));
        }

        Ok(paths)
    }
}

