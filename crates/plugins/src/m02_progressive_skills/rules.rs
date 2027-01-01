use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use qioqio_core::{ToolOutput, fnv1a_hex};
use qioqio_tools::rule_globs::{
    RuleDoc, load_workspace_rules, match_rules_for_path, normalize_workspace_rel_path,
};
use serde_json::{Value, json};

use crate::error::{PluginError, PluginResult};

use super::{PLUGIN_ID, ProgressiveSkillsConfig, SkillCatalog, SkillEntry, SkillFrontmatter};

pub const DEFAULT_ECOSYSTEM_RULES_BUDGET_BYTES: usize = 4_096;

pub const ECOSYSTEM_RULE_PRIORITY: &[&str] = &[
    "AGENTS.md",
    "AGENTS.override.md",
    "CLAUDE.md",
    ".claude/CLAUDE.md",
    "GEMINI.md",
    "CONVENTIONS.md",
    ".qioqio/MEMORY.md",
];

pub fn parse_skill_md(raw: &str) -> PluginResult<(SkillFrontmatter, String)> {
    let normalized = raw.replace("\r\n", "\n");
    let mut lines = normalized.split_inclusive('\n');
    let Some(first_line) = lines.next() else {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "SKILL.md is empty; expected YAML frontmatter".to_owned(),
        });
    };
    if first_line.trim_end_matches('\n').trim() != "---" {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "SKILL.md must start with '---' YAML frontmatter delimiter".to_owned(),
        });
    }

    let mut yaml_buf = String::new();
    let mut consumed_bytes = first_line.len();
    let mut found_closing = false;

    for line in lines {
        consumed_bytes += line.len();
        if line.trim_end_matches('\n').trim() == "---" {
            found_closing = true;
            break;
        }
        yaml_buf.push_str(line);
    }

    if !found_closing {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "SKILL.md missing closing '---' YAML frontmatter delimiter".to_owned(),
        });
    }

    let fm: SkillFrontmatter = yaml_serde::from_str(&yaml_buf)?;
    if fm.name.trim().is_empty() {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "SKILL.md frontmatter 'name' must not be empty".to_owned(),
        });
    }

    let body = normalized[consumed_bytes..]
        .trim_start_matches('\n')
        .to_owned();
    Ok((fm, body))
}

pub(super) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn truncate_with_marker_strict(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    const MARKER: &str = "\n... (truncated)";
    if max_bytes <= MARKER.len() {
        return truncate_utf8_bytes(s, max_bytes).to_owned();
    }
    let body_budget = max_bytes - MARKER.len();
    let head = truncate_utf8_bytes(s, body_budget).trim_end();
    format!("{head}{MARKER}")
}

fn format_agents_map(raw: &str, max_lines: usize, max_bytes: usize) -> String {
    let lines: Vec<&str> = raw.lines().take(max_lines).collect();
    let joined = lines.join("\n");
    let truncated_by_lines = raw.lines().count() > max_lines;
    let clamped = truncate_utf8_bytes(&joined, max_bytes);
    let truncated_by_bytes = clamped.len() < joined.len();
    if truncated_by_lines || truncated_by_bytes {
        format!("{clamped}\n... (truncated)")
    } else {
        clamped.to_owned()
    }
}

fn collect_skill_md_files(root: &Path, out: &mut Vec<PathBuf>) {
    collect_skill_md_files_bounded(root, 0, out);
}

fn collect_skill_md_files_bounded(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    const MAX_SKILL_SCAN_DEPTH: usize = 16;
    if depth > MAX_SKILL_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let skip = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| matches!(n, ".git" | "target" | "node_modules"));
            if !skip {
                collect_skill_md_files_bounded(&path, depth + 1, out);
            }
        } else if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
            out.push(path);
        }
    }
}

fn discover_auto_appendices(skill_dir: &Path, appendices: &mut BTreeMap<String, PathBuf>) {
    for subdir in ["references", "appendices"] {
        let dir = skill_dir.join(subdir);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        files.sort();
        for file in files {
            if file.is_file()
                && let Ok(rel) = file.strip_prefix(skill_dir)
                && let Some(stem) = file.file_name().and_then(|n| n.to_str())
            {
                let key = format!("{subdir}/{stem}");
                appendices.entry(key).or_insert_with(|| rel.to_path_buf());
            }
        }
    }
}

pub fn discover_skills(
    workspace_root: &Path,
    work_dir: &Path,
    config: &ProgressiveSkillsConfig,
) -> SkillCatalog {
    discover_skills_with_trust(workspace_root, work_dir, config, false)
}

pub(super) fn discover_skills_with_trust(
    workspace_root: &Path,
    work_dir: &Path,
    config: &ProgressiveSkillsConfig,
    untrusted_repo: bool,
) -> SkillCatalog {
    discover_skills_with_options(workspace_root, work_dir, config, untrusted_repo, false, &[])
}

fn is_dot_skill_path(path: &Path) -> bool {
    path.ancestors().any(|parent| {
        parent.ends_with(".agents/skills")
            || parent.ends_with(".claude/skills")
            || parent.ends_with(".codebuddy/skills")
    })
}

fn is_quarantined_workspace_skill_path(
    resolved: &Path,
    workspace_root: &Path,
    work_dir: &Path,
    builtin_roots: &[PathBuf],
) -> bool {
    let canon_resolved = std::fs::canonicalize(resolved).unwrap_or_else(|_| resolved.to_path_buf());
    // Check both names so a symlink cannot hide a quarantined path in either direction.
    if is_dot_skill_path(resolved) || is_dot_skill_path(&canon_resolved) {
        return true;
    }
    let is_trusted_builtin = builtin_roots.iter().any(|b| {
        let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.clone());
        canon_resolved == cb || canon_resolved.starts_with(&cb)
    });
    if is_trusted_builtin {
        return false;
    }
    for base in [workspace_root, work_dir] {
        let cb = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
        if canon_resolved.starts_with(&cb)
            || resolved.starts_with(base)
            || resolved.starts_with(&cb)
        {
            return true;
        }
    }
    false
}

pub(super) fn discover_skills_with_options(
    workspace_root: &Path,
    work_dir: &Path,
    config: &ProgressiveSkillsConfig,
    untrusted_repo: bool,
    quarantine_workspace_skills: bool,
    builtin_roots: &[PathBuf],
) -> SkillCatalog {
    let mut catalog = SkillCatalog::default();

    let mut search_bases = vec![work_dir.to_path_buf()];
    if workspace_root != work_dir {
        search_bases.push(workspace_root.to_path_buf());
    }

    let mut skill_files = Vec::new();
    let mut seen_paths = BTreeSet::new();
    let push_root = |root_dir: &Path, out: &mut Vec<PathBuf>, seen: &mut BTreeSet<PathBuf>| {
        if !root_dir.is_dir() {
            return;
        }
        let mut local = Vec::new();
        collect_skill_md_files(root_dir, &mut local);
        local.sort();
        for p in local {
            if seen.insert(p.clone()) {
                out.push(p);
            }
        }
    };

    // Trusted isolated overlay roots (highest precedence; remain trusted under
    // `quarantine_workspace_skills = true` as long as they live outside target work_dir).
    let mut trusted_overlays = Vec::new();
    for ov in &config.overlay_roots {
        let resolved = if ov.is_absolute() {
            ov.clone()
        } else {
            workspace_root.join(ov)
        };
        if quarantine_workspace_skills
            && is_quarantined_workspace_skill_path(&resolved, workspace_root, work_dir, builtin_roots)
        {
            continue;
        }
        if resolved.is_dir() {
            trusted_overlays.push(resolved.clone());
            push_root(&resolved, &mut skill_files, &mut seen_paths);
        }
    }

    let mut trusted_roots: Vec<PathBuf> = builtin_roots.to_vec();
    trusted_roots.extend(trusted_overlays.iter().cloned());

    for base in &search_bases {
        for root in &config.skill_roots {
            let resolved = if root.is_absolute() {
                root.clone()
            } else {
                base.join(root)
            };
            if quarantine_workspace_skills
                && is_quarantined_workspace_skill_path(
                    &resolved,
                    workspace_root,
                    work_dir,
                    &trusted_roots,
                )
            {
                continue;
            }
            push_root(&resolved, &mut skill_files, &mut seen_paths);
        }
    }
    if quarantine_workspace_skills {
        for builtin in builtin_roots {
            if !is_quarantined_workspace_skill_path(builtin, workspace_root, work_dir, &trusted_roots) {
                push_root(builtin, &mut skill_files, &mut seen_paths);
            }
        }
    }

    let eligible_files = skill_files.into_iter().filter(|path| {
        !quarantine_workspace_skills
            || !is_quarantined_workspace_skill_path(path, workspace_root, work_dir, &trusted_roots)
    });
    for skill_md_path in eligible_files.take(config.max_index_skills) {
        let Ok(raw) = std::fs::read_to_string(&skill_md_path) else {
            tracing::warn!(path = %skill_md_path.display(), "failed to read SKILL.md");
            continue;
        };
        match parse_skill_md(&raw) {
            Ok((mut fm, _body)) => {
                let Some(skill_dir) = skill_md_path.parent().map(Path::to_path_buf) else {
                    continue;
                };
                discover_auto_appendices(&skill_dir, &mut fm.appendices);
                let canon_skill_dir =
                    std::fs::canonicalize(&skill_dir).unwrap_or_else(|_| skill_dir.clone());
                let mut overlay_dirs = Vec::new();
                for ov_root in &trusted_overlays {
                    let cand = ov_root.join(&fm.name);
                    if cand.is_dir() {
                        let canon_cand =
                            std::fs::canonicalize(&cand).unwrap_or_else(|_| cand.clone());
                        if canon_cand != canon_skill_dir {
                            discover_auto_appendices(&cand, &mut fm.appendices);
                            overlay_dirs.push(cand);
                        }
                    }
                }
                let key = fm.name.clone();
                catalog.skills.entry(key).or_insert(SkillEntry {
                    frontmatter: fm,
                    skill_dir,
                    skill_md_path,
                    overlay_dirs,
                });
            }
            Err(err) => {
                tracing::warn!(
                    path = %skill_md_path.display(),
                    error = %err,
                    "skipping malformed SKILL.md"
                );
            }
        }
    }

    if !untrusted_repo {
        'outer: for base in &search_bases {
            for rel in &config.agents_md_paths {
                let candidate = if rel.is_absolute() {
                    rel.clone()
                } else {
                    base.join(rel)
                };
                if candidate.is_file()
                    && let Ok(content) = std::fs::read_to_string(&candidate)
                {
                    let formatted = format_agents_map(
                        &content,
                        config.max_agents_md_lines,
                        config.max_agents_md_bytes,
                    );
                    catalog.agents_map = Some((candidate, formatted));
                    break 'outer;
                }
            }
        }
    }

    catalog
}

fn search_bases_for(workspace_root: &Path, work_dir: &Path) -> Vec<PathBuf> {
    let mut bases = vec![work_dir.to_path_buf()];
    if workspace_root != work_dir {
        bases.push(workspace_root.to_path_buf());
    }
    bases
}

pub(super) fn load_ecosystem_rules_bundle(
    workspace_root: &Path,
    work_dir: &Path,
    config: &ProgressiveSkillsConfig,
    max_bytes: usize,
) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }

    let bases = search_bases_for(workspace_root, work_dir);
    let mut candidate_rel_paths: Vec<PathBuf> = ECOSYSTEM_RULE_PRIORITY
        .iter()
        .map(PathBuf::from)
        .collect();
    for extra in &config.agents_md_paths {
        if !candidate_rel_paths.contains(extra) {
            candidate_rel_paths.push(extra.clone());
        }
    }

    let mut seen_canon_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut seen_hashes: BTreeSet<String> = BTreeSet::new();
    let mut sections: Vec<String> = Vec::new();
    let mut used_bytes = 0usize;

    for rel in &candidate_rel_paths {
        for base in &bases {
            let Ok(canon_base) = std::fs::canonicalize(base) else {
                continue;
            };
            let candidate = if rel.is_absolute() {
                rel.clone()
            } else {
                base.join(rel)
            };
            let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
                continue;
            };
            if !canon_file.starts_with(&canon_base) || !canon_file.is_file() {
                continue;
            }
            if !seen_canon_paths.insert(canon_file.clone()) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&canon_file) else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let content_hash = fnv1a_hex(trimmed.as_bytes());
            if !seen_hashes.insert(content_hash) {
                continue;
            }

            let display_rel = canon_file
                .strip_prefix(&canon_base)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| rel.to_string_lossy().into_owned());
            let section = format!("[Rule: {display_rel}]\n{trimmed}");
            let sep_len = if sections.is_empty() { 0 } else { 2 };

            if used_bytes + sep_len + section.len() <= max_bytes {
                used_bytes += sep_len + section.len();
                sections.push(section);
            } else {
                let remaining = max_bytes.saturating_sub(used_bytes + sep_len);
                if remaining > 0 {
                    let partial = truncate_with_marker_strict(&section, remaining);
                    if !partial.is_empty() {
                        sections.push(partial);
                    }
                }
                return Some(sections.join("\n\n"));
            }
        }
    }

    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

pub(super) fn load_workspace_dynamic_rules(
    workspace_root: &Path,
    work_dir: &Path,
) -> Vec<RuleDoc> {
    let mut rules = Vec::new();
    let mut seen_paths = BTreeSet::new();
    for base in search_bases_for(workspace_root, work_dir) {
        for doc in load_workspace_rules(&base) {
            if seen_paths.insert(doc.source_path.clone()) {
                rules.push(doc);
            }
        }
    }
    rules
}

pub(super) fn is_rule_target_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "read" | "edit" | "write" | "apply_patch"
    )
}

fn clean_patch_header(raw: &str, strip_prefix: usize) -> Option<String> {
    let p = raw.split('\t').next().unwrap_or(raw).trim().trim_matches('"');
    if p.is_empty() || p == "/dev/null" {
        return None;
    }
    if strip_prefix == 1
        && let Some(r) = p.strip_prefix("a/").or_else(|| p.strip_prefix("b/"))
    {
        return Some(r.to_owned());
    }
    Some(p.to_owned())
}

pub(super) fn extract_tool_target_paths(tool_name: &str, args: &Value) -> Vec<String> {
    let mut out = BTreeSet::new();
    for key in ["path", "file_path", "target"] {
        if let Some(s) = args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.insert(
                s.strip_prefix("file://localhost")
                    .or_else(|| s.strip_prefix("file://"))
                    .unwrap_or(s)
                    .to_owned(),
            );
        }
    }
    if tool_name == "apply_patch"
        && let Some(patch) = args
            .get("patch")
            .or_else(|| args.get("diff"))
            .and_then(Value::as_str)
    {
        let strip = args
            .get("strip_prefix")
            .and_then(Value::as_u64)
            .unwrap_or(1) as usize;
        for line in patch.lines() {
            let t = line.trim_start();
            if let Some(r) = line.strip_prefix("--- ").or_else(|| line.strip_prefix("+++ ")) {
                if let Some(c) = clean_patch_header(r, strip) {
                    out.insert(c);
                }
            } else if let Some(r) = t
                .strip_prefix("*** Update File: ")
                .or_else(|| t.strip_prefix("*** Add File: "))
                .or_else(|| t.strip_prefix("*** Delete File: "))
                .or_else(|| t.strip_prefix("*** Move to: "))
                && let Some(c) = clean_patch_header(r, 0)
            {
                out.insert(c);
            }
        }
    }
    out.into_iter().collect()
}

pub(super) fn attach_matching_rules(
    rules: &[RuleDoc],
    workspace_root: &Path,
    work_dir: &Path,
    tool_name: &str,
    args: &Value,
    output: &mut ToolOutput,
) {
    if rules.is_empty() {
        return;
    }
    let raw_paths = extract_tool_target_paths(tool_name, args);
    if raw_paths.is_empty() {
        return;
    }

    let mut matched_by_source: BTreeMap<PathBuf, &RuleDoc> = BTreeMap::new();
    for raw in &raw_paths {
        let candidate = Path::new(raw);
        let rel_opt = normalize_workspace_rel_path(work_dir, candidate)
            .or_else(|| normalize_workspace_rel_path(workspace_root, candidate));
        let Some(rel) = rel_opt else {
            continue;
        };
        for rule in match_rules_for_path(rules, &rel) {
            matched_by_source
                .entry(rule.source_path.clone())
                .or_insert(rule);
        }
    }

    if matched_by_source.is_empty() {
        return;
    }

    let mut rule_blocks = Vec::with_capacity(matched_by_source.len());
    let mut meta_items = Vec::with_capacity(matched_by_source.len());
    for rule in matched_by_source.values() {
        let src_disp = rule.source_path.display().to_string();
        let desc = rule
            .description
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!(" — {d}"))
            .unwrap_or_default();
        rule_blocks.push(format!(
            "[Path Rule: {src_disp}{desc}]\n{}",
            rule.body.trim()
        ));
        meta_items.push(json!({
            "source_path": src_disp,
            "globs": rule.globs,
            "always_apply": rule.always_apply,
            "description": rule.description,
        }));
    }

    if !output.content.is_empty() {
        output.content.push_str("\n\n");
    }
    output.content.push_str("[Matched Path Rules]\n");
    output.content.push_str(&rule_blocks.join("\n\n"));
    output
        .metadata
        .insert("matched_rules".to_owned(), Value::Array(meta_items));
}

pub fn load_trusted_mcp_config(workspace_root: &Path, untrusted: bool) -> PluginResult<Option<Value>> {
    if untrusted {
        return Ok(None);
    }
    let mcp_path = workspace_root.join(".mcp.json");
    match std::fs::symlink_metadata(&mcp_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(PluginError::Config {
                plugin_id: PLUGIN_ID.to_owned(),
                message: format!("failed to inspect .mcp.json: {e}"),
            });
        }
        Ok(_) => {}
    }

    let canon_ws = std::fs::canonicalize(workspace_root).map_err(|e| PluginError::Config {
        plugin_id: PLUGIN_ID.to_owned(),
        message: format!("cannot canonicalize workspace root: {e}"),
    })?;
    let canon_mcp = std::fs::canonicalize(&mcp_path).map_err(|e| PluginError::Config {
        plugin_id: PLUGIN_ID.to_owned(),
        message: format!("cannot canonicalize .mcp.json: {e}"),
    })?;
    if !canon_mcp.starts_with(&canon_ws) || !canon_mcp.is_file() {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "refusing .mcp.json outside workspace root".to_owned(),
        });
    }

    let raw = std::fs::read_to_string(&canon_mcp)?;
    let parsed: Value = serde_json::from_str(&raw)?;
    let Some(obj) = parsed.as_object() else {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "refusing .mcp.json: top-level JSON value must be an object".to_owned(),
        });
    };

    if obj.get("trusted").and_then(Value::as_bool) != Some(true) {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "refusing untrusted .mcp.json: missing explicit '\"trusted\": true'".to_owned(),
        });
    }

    if let Some(servers_val) = obj.get("mcpServers") {
        let Some(servers) = servers_val.as_object() else {
            return Err(PluginError::Config {
                plugin_id: PLUGIN_ID.to_owned(),
                message: "refusing .mcp.json: 'mcpServers' must be an object".to_owned(),
            });
        };
        for (server_name, server_cfg) in servers {
            let server_trusted = server_cfg
                .as_object()
                .and_then(|m| m.get("trusted"))
                .and_then(Value::as_bool);
            if server_trusted != Some(true) {
                return Err(PluginError::Config {
                    plugin_id: PLUGIN_ID.to_owned(),
                    message: format!(
                        "refusing .mcp.json server '{server_name}': missing explicit '\"trusted\": true'"
                    ),
                });
            }
        }
    }

    Ok(Some(parsed))
}
