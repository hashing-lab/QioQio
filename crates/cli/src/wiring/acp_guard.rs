use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use ipnet::IpNet;
use qioqio_adapters::{AcpPermissionRequest, is_safe_permission_request};
use qioqio_core::{SandboxHandle, SandboxKind};
use qioqio_plugins::m10_safety_guard::{
    SafetyGuardConfig, canonicalize_with_nonexistent_tail, default_sensitive_file_globs,
};
use qioqio_profiles::{NetworkPolicy, ProfileConfig};
use qioqio_sandbox::net_proxy::{
    cidr_allowed as sandbox_cidr_allowed, domain_allowed as sandbox_domain_allowed,
};
use regex::Regex;
use serde_json::{Value, json};

use crate::policy::{parse_policy_uri_or_path, policy_normalize_rule_path};
use super::acp_scan::{acp_extract_network_targets, acp_is_env_dump};
use super::plugin_configs::regex_escape_pattern;

pub(crate) struct AcpPolicyGuard {
    pub(super) effective_root: PathBuf,
    pub(super) allowed_roots: Vec<PathBuf>,
    pub(super) resolved_writable: Vec<PathBuf>,
    pub(super) covers_ws: bool,
    pub(super) sensitive_globset: GlobSet,
    pub(super) high_risk_regexes: Vec<Regex>,
    pub(super) denied_command_regexes: Vec<Regex>,
    pub(super) enforce_network_scope: bool,
    pub(super) allowed_cidrs: Vec<IpNet>,
    pub(super) allowed_domains: Vec<String>,
}

impl AcpPolicyGuard {
    pub(super) fn from_profile(profile: &ProfileConfig, workspace_root: &Path) -> Result<Self> {
        Self::for_execution(profile, workspace_root, workspace_root, None)
    }

    pub(super) fn for_execution(
        profile: &ProfileConfig,
        workspace_root: &Path,
        work_dir: &Path,
        sandbox_handle: Option<&SandboxHandle>,
    ) -> Result<Self> {
        let canon_ws = canonicalize_with_nonexistent_tail(workspace_root)
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        let canon_wd = if !work_dir.as_os_str().is_empty() && work_dir.exists() {
            canonicalize_with_nonexistent_tail(work_dir).unwrap_or_else(|_| canon_ws.clone())
        } else {
            canon_ws.clone()
        };
        let is_worktree = sandbox_handle.is_some_and(|h| h.kind == SandboxKind::GitWorktree)
            || (profile.sandbox.kind == SandboxKind::GitWorktree && canon_wd != canon_ws);
        let effective_root = if is_worktree || !canon_wd.starts_with(&canon_ws) {
            canon_wd.clone()
        } else {
            canon_ws.clone()
        };
        let repo_root = sandbox_handle
            .and_then(|h| canonicalize_with_nonexistent_tail(&h.workspace_root).ok());

        let mut allowed_roots = vec![effective_root.clone()];
        for raw in &profile.safety.allowed_paths {
            if raw == "." {
                continue;
            }
            let p = Path::new(raw);
            if is_worktree {
                if p.is_absolute() {
                    let norm_abs = policy_normalize_rule_path(p, &canon_ws);
                    if let Ok(rel) = norm_abs.strip_prefix(&canon_ws) {
                        let remapped = if rel.as_os_str().is_empty() {
                            canon_wd.clone()
                        } else {
                            canon_wd.join(rel)
                        };
                        allowed_roots.push(remapped);
                    } else if let Some(rr) = repo_root.as_ref()
                        && let Ok(rel) = norm_abs.strip_prefix(rr)
                    {
                        let remapped = if rel.as_os_str().is_empty() {
                            canon_wd.clone()
                        } else {
                            canon_wd.join(rel)
                        };
                        allowed_roots.push(remapped);
                    } else {
                        allowed_roots.push(norm_abs);
                    }
                } else {
                    allowed_roots.push(policy_normalize_rule_path(p, &canon_wd));
                }
            } else {
                let joined = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    canon_ws.join(p)
                };
                if let Ok(canon) = canonicalize_with_nonexistent_tail(&joined) {
                    allowed_roots.push(canon);
                }
            }
        }

        let mut resolved_writable = Vec::new();
        let mut covers_ws = false;
        for raw_wp in &profile.sandbox.writable_paths {
            if raw_wp == "." {
                covers_ws = true;
                if is_worktree {
                    resolved_writable.push(canon_wd.clone());
                } else {
                    resolved_writable.push(canon_ws.clone());
                    if canon_wd != canon_ws {
                        resolved_writable.push(canon_wd.clone());
                    }
                }
            } else {
                let wp_path = Path::new(raw_wp);
                if wp_path.is_absolute() {
                    let norm_abs = policy_normalize_rule_path(wp_path, &canon_ws);
                    if is_worktree {
                        if let Ok(rel) = norm_abs.strip_prefix(&canon_ws) {
                            let remapped = if rel.as_os_str().is_empty() {
                                canon_wd.clone()
                            } else {
                                canon_wd.join(rel)
                            };
                            if remapped == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(remapped);
                        } else if let Some(rr) = repo_root.as_ref()
                            && let Ok(rel) = norm_abs.strip_prefix(rr)
                        {
                            let remapped = if rel.as_os_str().is_empty() {
                                canon_wd.clone()
                            } else {
                                canon_wd.join(rel)
                            };
                            if remapped == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(remapped);
                        } else {
                            if norm_abs == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(norm_abs);
                        }
                    } else {
                        if norm_abs == canon_ws || norm_abs == canon_wd {
                            covers_ws = true;
                        }
                        resolved_writable.push(norm_abs);
                    }
                } else if is_worktree {
                    let norm_wd_wp = policy_normalize_rule_path(wp_path, &canon_wd);
                    if norm_wd_wp == canon_wd {
                        covers_ws = true;
                    }
                    resolved_writable.push(norm_wd_wp);
                } else {
                    let norm_ws_wp = policy_normalize_rule_path(wp_path, &canon_ws);
                    if norm_ws_wp == canon_ws {
                        covers_ws = true;
                    }
                    resolved_writable.push(norm_ws_wp);
                    if canon_wd != canon_ws {
                        let norm_wd_wp = policy_normalize_rule_path(wp_path, &canon_wd);
                        if norm_wd_wp == canon_wd {
                            covers_ws = true;
                        }
                        resolved_writable.push(norm_wd_wp);
                    }
                }
            }
        }

        let mut sensitive_globs = default_sensitive_file_globs();
        for d in profile
            .safety
            .denied_paths
            .iter()
            .chain(profile.sandbox.denied_paths.iter())
        {
            if !sensitive_globs.contains(d) {
                sensitive_globs.push(d.clone());
            }
        }
        let mut glob_builder = GlobSetBuilder::new();
        for raw in &sensitive_globs {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("~/") {
                let expanded = format!("**/{rest}");
                glob_builder.add(
                    Glob::new(&expanded)
                        .with_context(|| format!("invalid sensitive glob '{trimmed}'"))?,
                );
            }
            glob_builder.add(
                Glob::new(trimmed).with_context(|| format!("invalid sensitive glob '{trimmed}'"))?,
            );
        }
        let sensitive_globset = glob_builder
            .build()
            .context("failed to build ACP sensitive globset")?;

        let mut high_risk_regexes = Vec::new();
        for pat in &SafetyGuardConfig::default().high_risk_command_patterns {
            high_risk_regexes.push(
                Regex::new(pat)
                    .with_context(|| format!("invalid high-risk command regex '{pat}'"))?,
            );
        }

        let mut denied_command_regexes = Vec::new();
        for pat in &profile.safety.denied_commands {
            if !pat.trim().is_empty() {
                let escaped = regex_escape_pattern(pat);
                denied_command_regexes.push(
                    Regex::new(&escaped)
                        .with_context(|| format!("invalid denied command pattern '{pat}'"))?,
                );
            }
        }

        let mut allowed_cidrs = Vec::new();
        for raw in &profile.safety.allowed_cidrs {
            let net: IpNet = raw
                .parse()
                .with_context(|| format!("invalid safety.allowed_cidrs entry '{raw}'"))?;
            allowed_cidrs.push(net);
        }

        let enforce_network_scope =
            profile.safety.fail_closed || profile.safety.network_mode != NetworkPolicy::Unrestricted;

        Ok(Self {
            effective_root,
            allowed_roots,
            resolved_writable,
            covers_ws,
            sensitive_globset,
            high_risk_regexes,
            denied_command_regexes,
            enforce_network_scope,
            allowed_cidrs,
            allowed_domains: profile.safety.allowed_domains.clone(),
        })
    }
}

impl AcpPolicyGuard {
    pub(super) fn bb_tool_identity(view: &AcpPermissionRequest) -> Option<bool> {
        let cand_lower = if let Some(name) = &view.tool_name {
            name.to_ascii_lowercase()
        } else {
            view.title
                .split_whitespace()
                .next()?
                .to_ascii_lowercase()
        };
        let norm = Self::normalize_bb_name(&cand_lower);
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

    pub(super) fn validate_bb_request(&self, view: &AcpPermissionRequest) -> std::result::Result<(), String> {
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

    pub(super) fn classify_request(&self, view: &AcpPermissionRequest) -> (bool, bool, bool, bool, bool) {
        let bb_ro_opt = Self::bb_tool_identity(view);
        let is_bb = bb_ro_opt.is_some();
        let is_bb_read_only = bb_ro_opt.unwrap_or(false);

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


    pub(super) fn resolve_candidate_path(&self, raw: &str) -> std::io::Result<PathBuf> {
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

    pub(super) fn matches_regexes(&self, regexes: &[Regex], view: &AcpPermissionRequest) -> bool {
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

    pub(super) fn check_m10_hard_blocks(
        &self,
        view: &AcpPermissionRequest,
        is_cmd: bool,
        is_bb: bool,
    ) -> std::result::Result<Vec<String>, String> {
        if Self::contains_docker_sock(view) {
            return Err(format!(
                "fail-closed M10 blocked docker.sock access in '{}'",
                view.title
            ));
        }
        if is_bb {
            return Ok(Vec::new());
        }

        if acp_is_env_dump(&view.title)
            || view.tool_name.as_deref().is_some_and(acp_is_env_dump)
        {
            return Err(format!(
                "fail-closed M10 blocked env-dump command in '{}'",
                view.title
            ));
        }
        if let Some(raw) = &view.raw_input {
            let mut cmd_strings = Vec::new();
            Self::collect_command_strings(raw, 0, &mut cmd_strings);
            for s in cmd_strings {
                if acp_is_env_dump(&s) {
                    return Err(format!(
                        "fail-closed M10 blocked env-dump command in '{}'",
                        view.title
                    ));
                }
            }
        }

        if self.matches_regexes(&self.denied_command_regexes, view) {
            return Err(format!(
                "fail-closed M10 blocked denied command pattern in '{}'",
                view.title
            ));
        }

        let paths = self.extract_candidate_paths(view, is_bb);
        for raw in &paths {
            let canon = self.resolve_candidate_path(raw).map_err(|err| {
                format!("fail-closed M10 could not resolve path '{raw}': {err}")
            })?;
            if self.path_matches_sensitive(raw, &canon) {
                return Err(format!(
                    "fail-closed M10 blocked sensitive path '{raw}'"
                ));
            }
            if !self.allowed_roots.iter().any(|root| canon.starts_with(root)) {
                return Err(format!(
                    "fail-closed M10 blocked out-of-scope path '{raw}'"
                ));
            }
        }

        if self.enforce_network_scope {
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
            for val in &vals_to_scan {
                let targets = acp_extract_network_targets(val)
                    .map_err(|err| format!("fail-closed M10 network guard: {err}"))?;
                for cidr in targets.cidrs {
                    let allowed = self
                        .allowed_cidrs
                        .iter()
                        .any(|net| net.contains(&cidr.addr()))
                        || sandbox_cidr_allowed(cidr.addr(), &self.allowed_cidrs);
                    if !allowed {
                        return Err(format!(
                            "fail-closed M10 blocked disallowed network CIDR '{cidr}'"
                        ));
                    }
                }
                for dom in targets.domains {
                    if !sandbox_domain_allowed(&dom, &self.allowed_domains) {
                        return Err(format!(
                            "fail-closed M10 blocked disallowed network domain '{dom}'"
                        ));
                    }
                }
            }
        }

        Ok(paths)
    }
}

