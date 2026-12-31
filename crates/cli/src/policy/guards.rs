use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use qioqio_profiles::{ProfileConfig, TopologyKind};

/// Built-in default `roles.worker.visible_tools` list shipped in `profiles/scenarios/minimal.toml`.
pub const MINIMAL_DEFAULT_WORKER_VISIBLE_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "glob",
    "ls",
    "bash_pty",
    "audited_rg",
    "web_search",
    "web_fetch",
    "harness_status",
    "switch_scenario",
    "frontier_sweep",
    "schedule",
    "todo",
    "update_plan",
    "live_view",
    "screenshot",
];

pub const DEFAULT_ORCHESTRATOR_PLANNER_PROMPT: &str = "You are the Planner in orchestrator_worker mode. Perform read-only reconnaissance only; do NOT edit files or duplicate Worker implementation work. Produce a concise, actionable, step-by-step plan (files, symbols, verification steps) that will be written to blackboard key 'planner/plan' for the downstream Worker.";

pub const ORCHESTRATOR_PLANNER_EXCLUDED_TOOLS: &[&str] = &[
    "write",
    "edit",
    "bash_pty",
    "code_mode",
    "bb_delete",
];

/// Returns `true` when `role == "planner"` in `orchestrator_worker` topology without an explicit
/// `roles.planner.visible_tools` override, so write/execution tools are restricted to read-only reconnaissance.
pub fn is_default_readonly_orchestrator_planner(profile: &ProfileConfig, role: &str) -> bool {
    profile.scenario.topology == TopologyKind::OrchestratorWorker
        && role == "planner"
        && profile
            .roles
            .get("planner")
            .is_none_or(|b| b.visible_tools.is_none())
}

/// Resolves the effective `visible_tools` allowlist for `role`, preserving any custom role mask
/// verbatim while automatically unlocking tools belonging to optional plugins (such as
/// `m11_multi_agent_orchestrator` -> `spawn_subagent`) explicitly enabled over the unmodified
/// `minimal` scenario baseline (e.g., via Desktop's module overlay or CLI `/plugins enable`).
pub fn effective_role_visible_tools(
    profile: &ProfileConfig,
    role: &str,
) -> Option<BTreeSet<String>> {
    let role_visible = profile.roles.get(role)?.visible_tools.as_ref()?;
    let mut set: BTreeSet<String> = role_visible.iter().cloned().collect();
    let is_minimal_default_mask = set.len() == MINIMAL_DEFAULT_WORKER_VISIBLE_TOOLS.len()
        && MINIMAL_DEFAULT_WORKER_VISIBLE_TOOLS
            .iter()
            .all(|name| set.contains(*name));
    if profile.scenario.id == "minimal"
        && role == profile.scenario.default_role
        && is_minimal_default_mask
    {
        for plugin_id in profile.plugins.effective_enabled() {
            match plugin_id.as_str() {
                "m01_exact_search" => {
                    if profile.plugins.config.m01_exact_search.enable_ast_grep {
                        set.insert("ast_grep_wrapper".to_owned());
                    }
                }
                "m03_deferred_tools" => {
                    set.insert("tool_search".to_owned());
                    if profile.plugins.config.m03_deferred_tools.enable_codemode {
                        set.insert("code_mode".to_owned());
                    }
                }
                "m04_state_blackboard" => {
                    for tool in [
                        "bb_read",
                        "bb_write",
                        "bb_claim",
                        "bb_release",
                        "bb_list",
                        "todo",
                        "update_plan",
                        "live_view",
                        "schedule",
                    ] {
                        set.insert(tool.to_owned());
                    }
                }
                "m14_frontier_ledger" => {
                    for tool in [
                        "frontier_upsert",
                        "frontier_record_result",
                        "frontier_record_evidence",
                        "frontier_register_invariant",
                        "seed_code_surfaces",
                        "pump_frontier_wave",
                    ] {
                        set.insert(tool.to_owned());
                    }
                }
                "m15_fact_cloud" => {
                    for tool in ["fact_search", "fact_get", "fact_graph"] {
                        set.insert(tool.to_owned());
                    }
                    if profile.plugins.config.m15_fact_cloud.allow_agent_writes {
                        for tool in ["fact_record", "fact_revise", "fact_feedback"] {
                            set.insert(tool.to_owned());
                        }
                    }
                }
                "m16_asset_space" => {
                    set.insert("asset_search".to_owned());
                    if profile
                        .plugins
                        .config
                        .m16_asset_space
                        .as_ref()
                        .is_none_or(|c| c.allow_agent_writes)
                    {
                        set.insert("asset_write".to_owned());
                    }
                }
                "m18_pyrit_redteam" => {
                    if profile
                        .plugins
                        .config
                        .m18_pyrit_redteam
                        .as_ref()
                        .is_none_or(|c| c.expose_tools)
                    {
                        for tool in [
                            "pyrit_auto_jailbreak",
                            "pyrit_convert_prompt",
                            "pyrit_score_response",
                            "pyrit_get_transcript",
                        ] {
                            set.insert(tool.to_owned());
                        }
                    }
                }
                "m07_deterministic_verifier" => {
                    set.insert("deterministic_verify".to_owned());
                }
                "m11_multi_agent_orchestrator" => {
                    for tool in [
                        "spawn_subagent",
                        "wait_subagent",
                        "orchestrate_team",
                        "list_available_executors",
                        "manage_room_member_memory",
                    ] {
                        set.insert(tool.to_owned());
                    }
                    if profile
                        .plugins
                        .config
                        .m11_multi_agent_orchestrator
                        .leader_to_subagent_steering
                    {
                        set.insert("steer_subagent".to_owned());
                    }
                }
                _ => {}
            }
        }
        if profile.plugins.config.web_research.enabled {
            for tool in ["web_search", "web_fetch", "browser_research"] {
                if !profile
                    .plugins
                    .disabled_tools
                    .iter()
                    .any(|disabled| disabled.trim() == tool)
                {
                    set.insert(tool.to_owned());
                }
            }
        }
    }
    Some(set)
}

/// Returns the effective role instruction prompt for `role`, falling back to the default
/// read-only `planner` prompt in `orchestrator_worker` topology when unset.
pub fn effective_role_prompt<'a>(profile: &'a ProfileConfig, role: &str) -> Option<&'a str> {
    if let Some(trimmed) = profile
        .roles
        .get(role)
        .and_then(|b| b.role_prompt.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(trimmed);
    }
    if profile.scenario.topology == TopologyKind::OrchestratorWorker && role == "planner" {
        return Some(DEFAULT_ORCHESTRATOR_PLANNER_PROMPT);
    }
    None
}

pub(crate) fn policy_canonicalize_nearest(path: &Path) -> PathBuf {
    if path.exists()
        && let Ok(canon) = std::fs::canonicalize(path)
    {
        return canon;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => break,
        }
    }
    let mut base = if cur.exists() {
        std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf())
    } else {
        cur.to_path_buf()
    };
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    base
}

pub(crate) fn policy_normalize_rule_path(rule: &Path, base: &Path) -> PathBuf {
    let joined = if rule.is_absolute() {
        rule.to_path_buf()
    } else {
        base.join(rule)
    };
    let mut lexical = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => lexical.push(p.as_os_str()),
            Component::RootDir => lexical.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(s) => lexical.push(s),
        }
    }
    policy_canonicalize_nearest(&lexical)
}

fn percent_decode_uri_path(raw: &str) -> std::result::Result<String, String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("truncated percent escape in file URI".to_owned());
            }
            let hi = (bytes[i + 1] as char)
                .to_digit(16)
                .ok_or_else(|| "invalid hex escape in file URI".to_owned())?;
            let lo = (bytes[i + 2] as char)
                .to_digit(16)
                .ok_or_else(|| "invalid hex escape in file URI".to_owned())?;
            let b = ((hi << 4) | lo) as u8;
            if b == 0 {
                return Err("NUL byte in file URI".to_owned());
            }
            decoded.push(b);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return Err("raw NUL byte in file URI".to_owned());
            }
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(decoded).map_err(|_| "invalid UTF-8 in file URI".to_owned())?;
    if s.is_empty() || !s.starts_with('/') {
        return Err("file URI must decode to a non-empty absolute path".to_owned());
    }
    Ok(s)
}

pub(crate) fn parse_policy_uri_or_path(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("empty or NUL path".to_owned());
    }
    if trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        let rest = &trimmed[7..];
        let Some(slash_idx) = rest.find('/') else {
            return Err("file:// URI missing path component".to_owned());
        };
        let authority = &rest[..slash_idx];
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return Err(format!("non-local file:// URI host '{authority}' rejected fail-closed"));
        }
        let path_and_more = &rest[slash_idx..];
        let before_qf = path_and_more
            .split(['?', '#'])
            .next()
            .unwrap_or(path_and_more);
        return percent_decode_uri_path(before_qf);
    }
    if trimmed.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("file:/")) {
        let path_and_more = &trimmed[5..];
        let before_qf = path_and_more
            .split(['?', '#'])
            .next()
            .unwrap_or(path_and_more);
        return percent_decode_uri_path(before_qf);
    }
    if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
        return Err("malformed opaque file URI rejected fail-closed".to_owned());
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn policy_path_within_writable(
    raw_path: &str,
    effective_root: &Path,
    canon_wd: &Path,
    resolved_writable: &[PathBuf],
) -> bool {
    let Ok(parsed_path) = parse_policy_uri_or_path(raw_path) else {
        return false;
    };
    if parsed_path.contains("://") {
        return false;
    }
    let raw = Path::new(&parsed_path);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canon_wd.join(raw)
    };
    let mut cur = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if std::fs::symlink_metadata(&cur).is_ok() {
                    let Ok(canon) = std::fs::canonicalize(&cur) else {
                        return false;
                    };
                    cur = canon;
                }
                if !cur.pop() {
                    return false;
                }
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = std::fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    let Ok(canon) = std::fs::canonicalize(&cur) else {
                        return false;
                    };
                    cur = canon;
                }
            }
        }
    }
    let resolved = policy_canonicalize_nearest(&cur);
    resolved_writable.iter().any(|wp| {
        let wp_canon = policy_canonicalize_nearest(wp);
        resolved.starts_with(&wp_canon)
            && (resolved.starts_with(effective_root) || !wp_canon.starts_with(effective_root))
    })
}

fn clean_policy_diff_header_path(raw: &str, strip_prefix: usize) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    if without_ts == "/dev/null" {
        return None;
    }
    let unquoted = without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(without_ts);
    if unquoted.is_empty() {
        return None;
    }
    if strip_prefix == 0 {
        return Some(unquoted.to_owned());
    }
    if strip_prefix == 1 {
        if let Some(rest) = unquoted
            .strip_prefix("a/")
            .or_else(|| unquoted.strip_prefix("b/"))
            && !rest.is_empty()
        {
            return Some(rest.to_owned());
        }
        return Some(unquoted.to_owned());
    }
    if unquoted.starts_with('/') || unquoted.starts_with("..") {
        return Some(unquoted.to_owned());
    }
    let mut parts: Vec<&str> = unquoted
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect();
    if parts.len() > strip_prefix {
        parts.drain(0..strip_prefix);
        Some(parts.join("/"))
    } else {
        Some(unquoted.to_owned())
    }
}

fn clean_raw_p_diff_header_path(raw: &str, strip_prefix: usize) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    if without_ts == "/dev/null" {
        return None;
    }
    let unquoted = without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(without_ts);
    let mut parts: Vec<&str> = unquoted
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect();
    if strip_prefix > 0 && parts.len() > strip_prefix {
        parts.drain(0..strip_prefix);
    } else if strip_prefix >= parts.len() {
        parts.clear();
    }
    if parts.is_empty() {
        (!unquoted.is_empty()).then(|| unquoted.to_owned())
    } else {
        Some(parts.join("/"))
    }
}

pub(super) fn extract_raw_p_patch_targets(patch: &str, strip_prefix: usize) -> Vec<String> {
    let mut targets = Vec::new();
    for line in patch.lines() {
        if let Some(raw) = line
            .strip_prefix("--- ")
            .or_else(|| line.strip_prefix("+++ "))
            && let Some(cleaned) = clean_raw_p_diff_header_path(raw, strip_prefix)
            && !targets.contains(&cleaned)
        {
            targets.push(cleaned);
        }
    }
    targets
}

pub(crate) fn extract_patch_target_paths(patch: &str, strip_prefix: usize) -> Vec<String> {
    let mut targets = Vec::new();
    for line in patch.lines() {
        let trimmed_start = line.trim_start();
        if let Some(raw) = line
            .strip_prefix("--- ")
            .or_else(|| line.strip_prefix("+++ "))
        {
            if let Some(cleaned) = clean_policy_diff_header_path(raw, strip_prefix)
                && !targets.contains(&cleaned)
            {
                targets.push(cleaned);
            }
        } else if let Some(rest) = trimmed_start
            .strip_prefix("*** Update File: ")
            .or_else(|| trimmed_start.strip_prefix("*** Add File: "))
            .or_else(|| trimmed_start.strip_prefix("*** Delete File: "))
            .or_else(|| trimmed_start.strip_prefix("*** Move to: "))
            && let Some(cleaned) = clean_policy_diff_header_path(rest, 0)
            && !targets.contains(&cleaned)
        {
            targets.push(cleaned);
        }
    }
    targets
}

/// Resolves `"HEAD"` to the actual checked-out branch name in `workspace_root` (e.g. `"main"`).
pub fn resolve_git_target_branch(workspace_root: &Path, configured: &str) -> String {
    if configured.trim() != "HEAD" {
        return configured.to_owned();
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let branch = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if branch.is_empty() {
                "HEAD".to_owned()
            } else {
                branch
            }
        }
        _ => "HEAD".to_owned(),
    }
}

/// Ensures `.qioqio/` is ignored inside git info/exclude if `workspace_root` is a git repo.
pub fn ensure_qioqio_git_excluded(workspace_root: &Path) {
    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["rev-parse", "--git-common-dir"])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() {
        return;
    }
    let common_dir = {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            workspace_root.join(p)
        }
    };
    let info_dir = common_dir.join("info");
    if std::fs::create_dir_all(&info_dir).is_err() {
        return;
    }
    let exclude_path = info_dir.join("exclude");
    let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == ".qioqio/") {
        return;
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".qioqio/\n");
    let _ = std::fs::write(&exclude_path, updated);
}
