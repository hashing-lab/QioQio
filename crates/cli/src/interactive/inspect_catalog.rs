//! Claude Code-style `/skills` catalog & `/hooks` lifecycle inspector.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use qioqio_profiles::ProfileConfig;

use crate::policy::HarnessTelemetrySnapshot;

/// Metadata parsed from a discovered `SKILL.md` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredSkill {
    pub name: String,
    pub description: String,
    pub scope: &'static str,
    pub path: PathBuf,
}

fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> (String, String) {
    let mut name = fallback_name.to_owned();
    let mut desc = String::new();
    let mut lines = raw.lines();
    if lines.next().map(str::trim) == Some("---") {
        for line in lines {
            let t = line.trim();
            if t == "---" {
                break;
            }
            if let Some(rest) = t.strip_prefix("name:") {
                let v = rest.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    name = v.to_owned();
                }
            } else if let Some(rest) = t.strip_prefix("description:") {
                let v = rest.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    desc = v.to_owned();
                }
            }
        }
    }
    if desc.is_empty() {
        desc = raw
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("---") && !l.starts_with('#'))
            .unwrap_or("(no description)")
            .chars()
            .take(80)
            .collect();
    }
    (name, desc)
}

/// Discovers `SKILL.md` files across workspace `.codebuddy/skills/`, `.agents/skills/`,
/// built-in `skills/`, and global `$QIOQIO_HOME/skills/` & `~/.codebuddy/skills/`.
pub fn discover_skills(workdir: &Path, qioqio_home: &Path) -> Vec<DiscoveredSkill> {
    let mut roots: Vec<(&'static str, PathBuf)> = vec![
        ("codebuddy", workdir.join(".codebuddy").join("skills")),
        ("workspace", workdir.join(".agents").join("skills")),
        ("builtin", workdir.join("skills")),
        ("global", qioqio_home.join("skills")),
    ];
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        roots.push(("cb-global", home.join(".codebuddy").join("skills")));
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (scope, root) in roots {
        let Ok(rd) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in rd.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let skill_md = dir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let fallback = entry.file_name().to_string_lossy().into_owned();
            let raw = std::fs::read_to_string(&skill_md).unwrap_or_default();
            let (name, description) = parse_skill_frontmatter(&raw, &fallback);
            if seen.insert((scope, name.clone())) {
                out.push(DiscoveredSkill {
                    name,
                    description,
                    scope,
                    path: skill_md,
                });
            }
        }
    }
    out.sort_by(|a, b| a.scope.cmp(b.scope).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Executes `/skills [show <name>]`.
pub fn execute_skills_slash(
    workdir: &Path,
    qioqio_home: &Path,
    loaded_skills: &[String],
    raw_args: Option<&str>,
) -> Result<String> {
    let skills = discover_skills(workdir, qioqio_home);
    if let Some(trimmed) = raw_args.map(str::trim).filter(|s| !s.is_empty()) {
        let target = trimmed
            .strip_prefix("show ")
            .or_else(|| trimmed.strip_prefix("view "))
            .unwrap_or(trimmed)
            .trim();
        let Some(found) = skills
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(target))
        else {
            bail!("skill '{target}' not found (run `/skills` to list available skills)");
        };
        let raw = std::fs::read_to_string(&found.path)?;
        let lines: Vec<&str> = raw.lines().collect();
        let cap = 120usize;
        let preview = lines.iter().take(cap).copied().collect::<Vec<_>>().join("\n");
        let mut out = format!(
            "Skill '{}' [{}] ({}):\n{}",
            found.name,
            found.scope,
            found.path.display(),
            preview
        );
        if lines.len() > cap {
            let _ = write!(out, "\n… +{} more lines", lines.len() - cap);
        }
        return Ok(out);
    }

    if skills.is_empty() {
        return Ok(
            "No SKILL.md files discovered (.agents/skills/, skills/, or $QIOQIO_HOME/skills/).\nUse `/distill <name>` to create a reusable skill from this session."
                .to_owned(),
        );
    }
    let loaded_set: BTreeSet<&str> = loaded_skills.iter().map(String::as_str).collect();
    let mut out = format!(
        "Skills Catalog ({} discovered, {} loaded in session):\n",
        skills.len(),
        loaded_set.len()
    );
    for s in &skills {
        let status = if loaded_set.contains(s.name.as_str()) {
            "loaded"
        } else {
            "avail "
        };
        let short_desc: String = s.description.chars().take(72).collect();
        let _ = writeln!(
            out,
            "  [{status}] {:<24} ({:<9}) {}",
            s.name, s.scope, short_desc
        );
    }
    let _ = writeln!(
        out,
        "\nInspect a skill with `/skills show <name>` or create one with `/distill <name>`."
    );
    Ok(out.trim_end().to_owned())
}

/// Read-only summary of a CodeBuddy CLI lifecycle hook entry found in
/// `.codebuddy/settings.local.json`, `.codebuddy/settings.json`, or `~/.codebuddy/settings.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBuddyHookSummary {
    pub scope: &'static str,
    pub event: String,
    pub matcher: Option<String>,
    pub command_count: usize,
    pub source_path: PathBuf,
}

/// Discovers read-only CodeBuddy CLI hook rules across project and user settings files.
#[must_use]
pub fn discover_codebuddy_hooks(workdir: &Path, home_dir: Option<&Path>) -> Vec<CodeBuddyHookSummary> {
    let mut candidates: Vec<(&'static str, PathBuf)> = vec![
        ("project-local", workdir.join(".codebuddy").join("settings.local.json")),
        ("project", workdir.join(".codebuddy").join("settings.json")),
    ];
    if let Some(home) = home_dir {
        candidates.push(("user", home.join(".codebuddy").join("settings.json")));
    }
    let mut out = Vec::new();
    for (scope, path) in candidates {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(hooks_map) = doc.get("hooks").and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (event, rules_val) in hooks_map {
            let Some(rules) = rules_val.as_array() else {
                continue;
            };
            for rule in rules {
                let matcher = rule
                    .get("matcher")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let command_count = rule
                    .get("hooks")
                    .and_then(serde_json::Value::as_array)
                    .map_or(0, Vec::len);
                out.push(CodeBuddyHookSummary {
                    scope,
                    event: event.clone(),
                    matcher,
                    command_count,
                    source_path: path.clone(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.event.cmp(&b.event).then_with(|| a.scope.cmp(b.scope)));
    out
}

/// Formats Claude Code-style `/hooks` lifecycle & plugin hook overview, including read-only
/// CodeBuddy CLI hook summaries when `.codebuddy/settings*.json` or `~/.codebuddy/settings.json`
/// defines lifecycle hooks.
pub fn format_hooks_report_with_workspace(
    profile: &ProfileConfig,
    telemetry: &HarnessTelemetrySnapshot,
    workdir: Option<&Path>,
) -> String {
    let mut out = format_hooks_report(profile, telemetry);
    if let Some(ws) = workdir {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let cb_hooks = discover_codebuddy_hooks(ws, home.as_deref());
        if !cb_hooks.is_empty() {
            let _ = writeln!(out, "\nCodeBuddy CLI Hooks ({} rules, read-only):", cb_hooks.len());
            for h in cb_hooks.iter().take(16) {
                let matcher = h.matcher.as_deref().unwrap_or("*");
                let _ = writeln!(
                    out,
                    "  [{:<13}] {:<18} matcher={:<16} handlers={}",
                    h.scope, h.event, matcher, h.command_count
                );
            }
            if cb_hooks.len() > 16 {
                let _ = writeln!(out, "  … +{} more rules", cb_hooks.len() - 16);
            }
        }
    }
    out.trim_end().to_owned()
}

/// Formats Claude Code-style `/hooks` lifecycle & plugin hook overview.
pub fn format_hooks_report(profile: &ProfileConfig, telemetry: &HarnessTelemetrySnapshot) -> String {
    let mut out = String::from("Active Harness Lifecycle Hooks:\n");
    let _ = writeln!(
        out,
        "  Scenario: {}  |  Topology: {}  |  Mode: {}",
        telemetry.modules.scenario, telemetry.modules.topology, telemetry.modules.work_mode
    );
    let _ = writeln!(
        out,
        "  PreToolUse / Sandbox:  m06={} ({}), m10_safety_guard={}",
        telemetry.modules.sandbox_mode,
        telemetry.modules.sandbox_backend,
        if profile.plugins.enabled.iter().any(|p| p.contains("m10")) {
            "enabled"
        } else {
            "disabled"
        }
    );
    let stop_cmds = &profile.plugins.config.m07_deterministic_verifier.stop_verify_commands;
    let stop_summary = if stop_cmds.is_empty() {
        "(none — write-gated)".to_owned()
    } else {
        format!("{} (write-gated in interactive chat)", stop_cmds.join(" && "))
    };
    let _ = writeln!(out, "  Stop Verification:     m07 -> {stop_summary}");
    let _ = writeln!(
        out,
        "  Context Compaction:    m05 -> trigger at {}% (headroom {} tok, prefix cache {})",
        telemetry.context.autocompact_trigger_pct,
        telemetry.context.headroom_to_autocompact_tokens,
        if telemetry.context.prefix_cache_stable {
            "stable"
        } else {
            "reset"
        }
    );
    let _ = writeln!(
        out,
        "  Enabled Modules ({}):  {}",
        telemetry.modules.enabled.len(),
        if telemetry.modules.enabled.is_empty() {
            "(none)".to_owned()
        } else {
            telemetry.modules.enabled.join(", ")
        }
    );
    if !telemetry.modules.disabled.is_empty() {
        let _ = writeln!(
            out,
            "  Disabled Modules ({}): {}",
            telemetry.modules.disabled.len(),
            telemetry.modules.disabled.join(", ")
        );
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_and_displays_workspace_and_global_skills() {
        let root = std::env::temp_dir().join(format!("qioqio_skills_cat_{}", std::process::id()));
        let home = root.join("home");
        let _ = std::fs::remove_dir_all(&root);
        let ws_skill = root.join(".agents/skills/rust-perf");
        let gl_skill = home.join("skills/git-bisect");
        std::fs::create_dir_all(&ws_skill).unwrap();
        std::fs::create_dir_all(&gl_skill).unwrap();
        std::fs::write(
            ws_skill.join("SKILL.md"),
            "---\nname: rust-perf\ndescription: Profile Rust hot loops\n---\nUse flamegraph.\n",
        )
        .unwrap();
        std::fs::write(
            gl_skill.join("SKILL.md"),
            "# Git Bisect\nAutomate binary search over commits.\n",
        )
        .unwrap();

        let list = execute_skills_slash(&root, &home, &["rust-perf".to_owned()], None).unwrap();
        assert!(list.contains("[loaded] rust-perf"), "{list}");
        assert!(list.contains("[avail ] git-bisect"), "{list}");

        let body = execute_skills_slash(&root, &home, &[], Some("show rust-perf")).unwrap();
        assert!(body.contains("Use flamegraph."), "{body}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_codebuddy_project_skills_and_hooks() {
        let root = std::env::temp_dir().join(format!("qioqio_cb_inspect_{}", std::process::id()));
        let home = root.join("home");
        let _ = std::fs::remove_dir_all(&root);
        let cb_skill = root.join(".codebuddy/skills/amm-audit");
        std::fs::create_dir_all(&cb_skill).unwrap();
        std::fs::write(
            cb_skill.join("SKILL.md"),
            "---\nname: amm-audit\ndescription: StableSwap invariant checklist\n---\nInspect get_D.\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".codebuddy/settings.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo guard"}]}]}}"#,
        )
        .unwrap();

        let skills = discover_skills(&root, &home);
        assert!(
            skills.iter().any(|s| s.name == "amm-audit" && s.scope == "codebuddy"),
            "expected .codebuddy/skills entry in {skills:?}"
        );
        let hooks = discover_codebuddy_hooks(&root, Some(&home));
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].event, "PreToolUse");
        assert_eq!(hooks[0].matcher.as_deref(), Some("Bash"));
        assert_eq!(hooks[0].command_count, 1);

        let _ = std::fs::remove_dir_all(&root);
    }
}
