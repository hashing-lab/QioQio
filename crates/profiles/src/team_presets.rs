//! Declarative TOML Team Presets for multi-agent Room sessions.
//!
//! Presets merge in three layers by `preset.id` (project overrides user overrides built-in):
//! 1. Built-in presets (`builtin_team_presets()`)
//! 2. Optional user file: `$QIOQIO_HOME/team_presets.toml`
//! 3. Optional project file: `<project>/.qioqio/team_presets.toml`

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{ProfileError, ProfileResult};

/// File name used under `$QIOQIO_HOME/` and `<project>/.qioqio/`.
pub const TEAM_PRESETS_FILENAME: &str = "team_presets.toml";

const RESERVED_HANDLES: &[&str] = &["all", "everyone"];

fn default_native_executor() -> String {
    "native".to_owned()
}

/// Top-level TOML document for `team_presets.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamPresetsFile {
    #[serde(default)]
    pub presets: Vec<TeamPresetSpec>,
}

/// Declarative multi-agent Room team preset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamPresetSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub members: Vec<TeamPresetMemberSpec>,
}

/// Single member specification within a [`TeamPresetSpec`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamPresetMemberSpec {
    pub handle: String,
    pub display_name: String,
    #[serde(default = "default_native_executor")]
    pub executor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_prompt: Option<String>,
    /// Honest read-only flag enforced strictly by `native` members; external ACP executors
    /// manage their own permission mode and cannot claim `read_only = true`.
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub is_lead: bool,
}

/// Normalizes a member handle by trimming whitespace, stripping a single optional leading `@`,
/// and converting ASCII letters to lowercase.
#[must_use]
pub fn normalize_member_handle(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_at = trimmed.strip_prefix('@').unwrap_or(trimmed);
    without_at.to_ascii_lowercase()
}

fn is_valid_slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn mentions_antigravity(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("antigravity")
        || lower == "agy"
        || lower.starts_with("agy_")
        || lower.starts_with("agy-")
        || lower.ends_with("_agy")
        || lower.ends_with("-agy")
        || lower.contains(":agy")
        || lower.contains("_agy_")
        || lower.contains("-agy-")
}

fn validate_executor(preset_id: &str, handle: &str, executor: &str) -> ProfileResult<bool> {
    let exec = executor.trim();
    let field = format!("team_preset.{preset_id}.members.{handle}.executor");

    if exec == "native" {
        return Ok(true);
    }

    if let Some(adapter) = exec.strip_prefix("acp:") {
        if !is_valid_slug(adapter) {
            return Err(ProfileError::validation(
                field,
                format!(
                    "invalid ACP executor '{exec}': adapter must match [a-z0-9_-]+ (e.g. 'acp:claude_code', 'acp:codex', 'acp:antigravity', 'acp:zcode', 'acp:pi')"
                ),
            ));
        }
        if mentions_antigravity(adapter) && adapter != "antigravity" {
            return Err(ProfileError::validation(
                field,
                format!(
                    "disallowed executor '{exec}': Antigravity is only permitted via the official local ACP channel ('acp:antigravity'); reverse-proxy or unofficial channels are forbidden"
                ),
            ));
        }
        return Ok(false);
    }

    if mentions_antigravity(exec) {
        return Err(ProfileError::validation(
            field,
            format!(
                "disallowed executor '{exec}': Antigravity is only permitted via the official local ACP channel ('acp:antigravity'); reverse-proxy or unofficial channels are forbidden"
            ),
        ));
    }

    Err(ProfileError::validation(
        field,
        format!(
            "invalid executor '{exec}': expected 'native' or 'acp:<adapter>' (e.g. 'acp:claude_code', 'acp:codex', 'acp:antigravity', 'acp:zcode', 'acp:pi')"
        ),
    ))
}

/// Validates a [`TeamPresetSpec`] against structural, handle, executor, compliance, and
/// honest read-only invariants.
pub fn validate_team_preset(preset: &TeamPresetSpec) -> ProfileResult<()> {
    let id = preset.id.trim();
    if id.is_empty() {
        return Err(ProfileError::validation(
            "team_preset.id",
            "preset id must not be empty",
        ));
    }

    if preset.name.trim().is_empty() {
        return Err(ProfileError::validation(
            format!("team_preset.{id}.name"),
            "preset name must not be empty",
        ));
    }

    if preset.members.len() < 2 {
        return Err(ProfileError::validation(
            format!("team_preset.{id}.members"),
            format!(
                "team preset '{id}' must define at least 2 members (found {})",
                preset.members.len()
            ),
        ));
    }

    let mut seen_handles = HashSet::with_capacity(preset.members.len());
    let mut lead_count = 0usize;

    for (idx, member) in preset.members.iter().enumerate() {
        let handle = normalize_member_handle(&member.handle);
        if !is_valid_slug(&handle) {
            return Err(ProfileError::validation(
                format!("team_preset.{id}.members[{idx}].handle"),
                format!(
                    "invalid member handle '{}': normalized handle must match [a-z0-9_-]+",
                    member.handle
                ),
            ));
        }

        if RESERVED_HANDLES.contains(&handle.as_str()) {
            return Err(ProfileError::validation(
                format!("team_preset.{id}.members[{idx}].handle"),
                format!("member handle '@{handle}' is reserved and cannot be used"),
            ));
        }

        if !seen_handles.insert(handle.clone()) {
            return Err(ProfileError::validation(
                format!("team_preset.{id}.members[{idx}].handle"),
                format!("duplicate normalized member handle '@{handle}' in preset '{id}'"),
            ));
        }

        if member.display_name.trim().is_empty() {
            return Err(ProfileError::validation(
                format!("team_preset.{id}.members.{handle}.display_name"),
                format!("member '@{handle}' display_name must not be empty"),
            ));
        }

        let is_native = validate_executor(id, &handle, &member.executor)?;

        if let Some(provider) = member.provider.as_deref()
            && mentions_antigravity(provider.trim())
        {
            return Err(ProfileError::validation(
                format!("team_preset.{id}.members.{handle}.provider"),
                "Antigravity is only permitted via the official local ACP channel ('acp:antigravity'); reverse-proxy provider channels are forbidden",
            ));
        }

        if member.read_only && !is_native {
            return Err(ProfileError::validation(
                format!("team_preset.{id}.members.{handle}.read_only"),
                format!(
                    "member '@{handle}' uses external executor '{}' which cannot enforce read_only = true; only 'native' members support read_only",
                    member.executor.trim()
                ),
            ));
        }

        if member.is_lead {
            lead_count += 1;
        }
    }

    if lead_count > 1 {
        return Err(ProfileError::validation(
            format!("team_preset.{id}.members"),
            format!("team preset '{id}' may have at most 1 lead member (found {lead_count})"),
        ));
    }

    Ok(())
}

/// Built-in domain-agnostic Room team presets.
#[must_use]
pub fn builtin_team_presets() -> Vec<TeamPresetSpec> {
    vec![
        TeamPresetSpec {
            id: "dev-squad".to_owned(),
            name: "Dev Squad".to_owned(),
            description: "Three-member engineering squad with a coordinating lead, implementer, and read-only reviewer.".to_owned(),
            members: vec![
                TeamPresetMemberSpec {
                    handle: "lead".to_owned(),
                    display_name: "Lead".to_owned(),
                    executor: default_native_executor(),
                    provider: None,
                    model_id: None,
                    effort: None,
                    role_prompt: Some(
                        "Coordinate task decomposition, delegate implementation and review steps, and synthesize final decisions.".to_owned(),
                    ),
                    read_only: false,
                    is_lead: true,
                },
                TeamPresetMemberSpec {
                    handle: "coder".to_owned(),
                    display_name: "Coder".to_owned(),
                    executor: default_native_executor(),
                    provider: None,
                    model_id: None,
                    effort: None,
                    role_prompt: Some(
                        "Implement focused changes, run targeted checks, and report concrete verification results.".to_owned(),
                    ),
                    read_only: false,
                    is_lead: false,
                },
                TeamPresetMemberSpec {
                    handle: "reviewer".to_owned(),
                    display_name: "Reviewer".to_owned(),
                    executor: default_native_executor(),
                    provider: None,
                    model_id: None,
                    effort: None,
                    role_prompt: Some(
                        "Perform independent read-only code review for correctness, edge cases, and maintainability.".to_owned(),
                    ),
                    read_only: true,
                    is_lead: false,
                },
            ],
        },
        TeamPresetSpec {
            id: "dual-review".to_owned(),
            name: "Dual Review".to_owned(),
            description: "Two-member build-and-verify pair combining a builder with an independent read-only reviewer.".to_owned(),
            members: vec![
                TeamPresetMemberSpec {
                    handle: "builder".to_owned(),
                    display_name: "Builder".to_owned(),
                    executor: default_native_executor(),
                    provider: None,
                    model_id: None,
                    effort: None,
                    role_prompt: Some(
                        "Design and implement requested changes cleanly with targeted verification.".to_owned(),
                    ),
                    read_only: false,
                    is_lead: false,
                },
                TeamPresetMemberSpec {
                    handle: "reviewer".to_owned(),
                    display_name: "Reviewer".to_owned(),
                    executor: default_native_executor(),
                    provider: None,
                    model_id: None,
                    effort: None,
                    role_prompt: Some(
                        "Independently verify changes in read-only mode, checking correctness, regressions, and clarity.".to_owned(),
                    ),
                    read_only: true,
                    is_lead: false,
                },
            ],
        },
    ]
}

/// Parses and validates a `team_presets.toml` payload, normalizing preset IDs, executors,
/// and member handles.
pub fn parse_team_presets_toml(layer: &str, content: &str) -> ProfileResult<Vec<TeamPresetSpec>> {
    let parsed: TeamPresetsFile =
        toml::from_str(content).map_err(|err| ProfileError::toml_parse(layer, err))?;

    let mut seen_ids = HashSet::with_capacity(parsed.presets.len());
    let mut normalized = Vec::with_capacity(parsed.presets.len());

    for mut preset in parsed.presets {
        validate_team_preset(&preset)?;
        preset.id = preset.id.trim().to_owned();
        preset.name = preset.name.trim().to_owned();
        preset.description = preset.description.trim().to_owned();

        if !seen_ids.insert(preset.id.clone()) {
            return Err(ProfileError::validation(
                format!("team_preset.{}", preset.id),
                format!(
                    "duplicate preset id '{}' within layer '{layer}'",
                    preset.id
                ),
            ));
        }

        for member in &mut preset.members {
            member.handle = normalize_member_handle(&member.handle);
            member.display_name = member.display_name.trim().to_owned();
            member.executor = member.executor.trim().to_owned();
        }
        normalized.push(preset);
    }

    Ok(normalized)
}

fn load_optional_presets_file(path: &Path) -> ProfileResult<Vec<TeamPresetSpec>> {
    match std::fs::read_to_string(path) {
        Ok(raw) => parse_team_presets_toml(&path.display().to_string(), &raw),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(ProfileError::read_file(path, err)),
    }
}

fn merge_presets_by_id(target: &mut Vec<TeamPresetSpec>, incoming: Vec<TeamPresetSpec>) {
    for preset in incoming {
        if let Some(existing) = target.iter_mut().find(|item| item.id == preset.id) {
            *existing = preset;
        } else {
            target.push(preset);
        }
    }
}

/// Loads Room team presets by merging built-ins, optional `$QIOQIO_HOME/team_presets.toml`,
/// and optional `<project>/.qioqio/team_presets.toml` by `preset.id`
/// (project overrides user overrides built-in).
pub fn load_team_presets(
    qioqio_home: Option<&Path>,
    project_dir: Option<&Path>,
) -> ProfileResult<Vec<TeamPresetSpec>> {
    let mut merged = builtin_team_presets();

    if let Some(home) = qioqio_home {
        let user_file = home.join(TEAM_PRESETS_FILENAME);
        let user_presets = load_optional_presets_file(&user_file)?;
        merge_presets_by_id(&mut merged, user_presets);
    }

    if let Some(project) = project_dir {
        let project_file = project.join(".qioqio").join(TEAM_PRESETS_FILENAME);
        let project_presets = load_optional_presets_file(&project_file)?;
        merge_presets_by_id(&mut merged, project_presets);
    }

    Ok(merged)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "qioqio-team-presets-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn member(handle: &str, executor: &str, read_only: bool, is_lead: bool) -> TeamPresetMemberSpec {
        TeamPresetMemberSpec {
            handle: handle.to_owned(),
            display_name: handle.to_owned(),
            executor: executor.to_owned(),
            provider: None,
            model_id: None,
            effort: None,
            role_prompt: None,
            read_only,
            is_lead,
        }
    }

    #[test]
    fn builtin_presets_are_valid_and_domain_agnostic() {
        let builtins = builtin_team_presets();
        assert_eq!(builtins.len(), 2);
        assert_eq!(builtins[0].id, "dev-squad");
        assert_eq!(builtins[1].id, "dual-review");

        for preset in &builtins {
            validate_team_preset(preset).expect("built-in preset must validate");
        }

        let dev_squad = &builtins[0];
        let handles: Vec<&str> = dev_squad.members.iter().map(|m| m.handle.as_str()).collect();
        assert_eq!(handles, vec!["lead", "coder", "reviewer"]);
        assert!(dev_squad.members[0].is_lead);
        assert!(dev_squad.members[2].read_only);

        let dual = &builtins[1];
        let dual_handles: Vec<&str> = dual.members.iter().map(|m| m.handle.as_str()).collect();
        assert_eq!(dual_handles, vec!["builder", "reviewer"]);
        assert!(!dual.members[0].is_lead);
        assert!(dual.members[1].read_only);
    }

    #[test]
    fn toml_parsing_applies_defaults_and_normalizes_handles() {
        let raw = r#"
[[presets]]
id = "mixed-pair"
name = "Mixed Pair"
description = "Native lead paired with official ACP members"

[[presets.members]]
handle = "@Lead"
display_name = "Lead"
is_lead = true

[[presets.members]]
handle = "Codex_1"
display_name = "Codex"
executor = "acp:codex"
effort = "high"

[[presets.members]]
handle = "agy-helper"
display_name = "Antigravity"
executor = "acp:antigravity"
"#;

        let parsed = parse_team_presets_toml("inline", raw).expect("parse mixed preset");
        assert_eq!(parsed.len(), 1);
        let preset = &parsed[0];
        assert_eq!(preset.id, "mixed-pair");
        assert_eq!(preset.members[0].handle, "lead");
        assert_eq!(preset.members[0].executor, "native");
        assert!(preset.members[0].is_lead);
        assert!(!preset.members[0].read_only);
        assert_eq!(preset.members[1].handle, "codex_1");
        assert_eq!(preset.members[1].executor, "acp:codex");
        assert_eq!(preset.members[2].executor, "acp:antigravity");
    }

    #[test]
    fn deny_unknown_fields_rejects_extra_keys_at_all_levels() {
        let bad_root = r#"
unexpected_root = true
"#;
        assert!(parse_team_presets_toml("root", bad_root).is_err());

        let bad_preset = r#"
[[presets]]
id = "extra"
name = "Extra"
unknown_flag = 1

[[presets.members]]
handle = "a"
display_name = "A"

[[presets.members]]
handle = "b"
display_name = "B"
"#;
        assert!(parse_team_presets_toml("preset", bad_preset).is_err());

        let bad_member = r#"
[[presets]]
id = "extra-member"
name = "Extra Member"

[[presets.members]]
handle = "a"
display_name = "A"
bogus_key = "nope"

[[presets.members]]
handle = "b"
display_name = "B"
"#;
        assert!(parse_team_presets_toml("member", bad_member).is_err());
    }

    #[test]
    fn validation_rejects_invalid_handles_duplicates_and_reserved_names() {
        let invalid_chars = TeamPresetSpec {
            id: "bad-handle".to_owned(),
            name: "Bad Handle".to_owned(),
            description: String::new(),
            members: vec![
                member("good_one", "native", false, true),
                member("bad handle!", "native", false, false),
            ],
        };
        assert!(validate_team_preset(&invalid_chars).is_err());

        let reserved_all = TeamPresetSpec {
            id: "reserved-all".to_owned(),
            name: "Reserved".to_owned(),
            description: String::new(),
            members: vec![
                member("lead", "native", false, true),
                member("@ALL", "native", false, false),
            ],
        };
        assert!(validate_team_preset(&reserved_all).is_err());

        let reserved_everyone = TeamPresetSpec {
            id: "reserved-everyone".to_owned(),
            name: "Reserved".to_owned(),
            description: String::new(),
            members: vec![
                member("lead", "native", false, true),
                member("Everyone", "native", false, false),
            ],
        };
        assert!(validate_team_preset(&reserved_everyone).is_err());

        let duplicate_normalized = TeamPresetSpec {
            id: "dup-handle".to_owned(),
            name: "Dup Handle".to_owned(),
            description: String::new(),
            members: vec![
                member("@Coder", "native", false, true),
                member("coder", "native", false, false),
            ],
        };
        assert!(validate_team_preset(&duplicate_normalized).is_err());
    }

    #[test]
    fn validation_rejects_fewer_than_two_members_empty_id_and_multiple_leads() {
        let too_small = TeamPresetSpec {
            id: "solo".to_owned(),
            name: "Solo".to_owned(),
            description: String::new(),
            members: vec![member("lead", "native", false, true)],
        };
        assert!(validate_team_preset(&too_small).is_err());

        let empty_id = TeamPresetSpec {
            id: "   ".to_owned(),
            name: "Empty Id".to_owned(),
            description: String::new(),
            members: vec![
                member("a", "native", false, true),
                member("b", "native", false, false),
            ],
        };
        assert!(validate_team_preset(&empty_id).is_err());

        let two_leads = TeamPresetSpec {
            id: "two-leads".to_owned(),
            name: "Two Leads".to_owned(),
            description: String::new(),
            members: vec![
                member("a", "native", false, true),
                member("b", "native", false, true),
            ],
        };
        assert!(validate_team_preset(&two_leads).is_err());
    }

    #[test]
    fn validation_enforces_executors_antigravity_redline_and_honest_read_only() {
        let acp_read_only = TeamPresetSpec {
            id: "acp-ro".to_owned(),
            name: "ACP Read Only".to_owned(),
            description: String::new(),
            members: vec![
                member("lead", "native", false, true),
                member("ext", "acp:claude_code", true, false),
            ],
        };
        let err = validate_team_preset(&acp_read_only).expect_err("ACP cannot claim read_only");
        assert!(err.to_string().contains("read_only"), "err={err}");

        for forbidden_exec in [
            "antigravity",
            "proxy:antigravity",
            "acp:antigravity_proxy",
            "acp:agy_reverse",
            "acp:",
            "acp:Bad Upper",
            "cli:custom",
        ] {
            let spec = TeamPresetSpec {
                id: "bad-exec".to_owned(),
                name: "Bad Exec".to_owned(),
                description: String::new(),
                members: vec![
                    member("lead", "native", false, true),
                    member("helper", forbidden_exec, false, false),
                ],
            };
            assert!(
                validate_team_preset(&spec).is_err(),
                "expected executor '{forbidden_exec}' to be rejected"
            );
        }

        let mut bad_provider_member = member("helper", "native", false, false);
        bad_provider_member.provider = Some("antigravity-proxy".to_owned());
        let bad_provider = TeamPresetSpec {
            id: "bad-provider".to_owned(),
            name: "Bad Provider".to_owned(),
            description: String::new(),
            members: vec![member("lead", "native", false, true), bad_provider_member],
        };
        assert!(validate_team_preset(&bad_provider).is_err());

        for allowed_exec in [
            "native",
            "acp:claude_code",
            "acp:codex",
            "acp:antigravity",
            "acp:zcode",
            "acp:pi",
        ] {
            let spec = TeamPresetSpec {
                id: "ok-exec".to_owned(),
                name: "Ok Exec".to_owned(),
                description: String::new(),
                members: vec![
                    member("lead", "native", false, true),
                    member("helper", allowed_exec, false, false),
                ],
            };
            validate_team_preset(&spec)
                .unwrap_or_else(|e| panic!("expected '{allowed_exec}' to be valid: {e}"));
        }
    }

    #[test]
    fn layered_loader_merges_project_over_user_over_builtin() {
        let home = temp_dir("home");
        let project = temp_dir("project");
        std::fs::create_dir_all(project.join(".qioqio")).expect("create project .qioqio");

        // Built-ins only when directories have no files yet.
        let baseline = load_team_presets(Some(&home), Some(&project)).expect("load baseline");
        assert_eq!(baseline, builtin_team_presets());

        // User layer overrides `dev-squad` and adds `user-trio`.
        std::fs::write(
            home.join(TEAM_PRESETS_FILENAME),
            r#"
[[presets]]
id = "dev-squad"
name = "User Dev Squad"

[[presets.members]]
handle = "lead"
display_name = "User Lead"
is_lead = true

[[presets.members]]
handle = "worker"
display_name = "User Worker"
executor = "acp:claude_code"

[[presets]]
id = "user-trio"
name = "User Trio"

[[presets.members]]
handle = "alpha"
display_name = "Alpha"
is_lead = true

[[presets.members]]
handle = "beta"
display_name = "Beta"
"#,
        )
        .expect("write user presets");

        // Project layer overrides `dev-squad` again and adds `project-pair`.
        std::fs::write(
            project.join(".qioqio").join(TEAM_PRESETS_FILENAME),
            r#"
[[presets]]
id = "dev-squad"
name = "Project Dev Squad"

[[presets.members]]
handle = "lead"
display_name = "Project Lead"
is_lead = true

[[presets.members]]
handle = "auditor"
display_name = "Project Auditor"
read_only = true

[[presets]]
id = "project-pair"
name = "Project Pair"

[[presets.members]]
handle = "one"
display_name = "One"

[[presets.members]]
handle = "two"
display_name = "Two"
"#,
        )
        .expect("write project presets");

        let merged = load_team_presets(Some(&home), Some(&project)).expect("load layered");
        let ids: Vec<&str> = merged.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["dev-squad", "dual-review", "user-trio", "project-pair"]
        );

        let dev_squad = merged.iter().find(|p| p.id == "dev-squad").unwrap();
        assert_eq!(dev_squad.name, "Project Dev Squad");
        assert_eq!(dev_squad.members[1].handle, "auditor");
        assert!(dev_squad.members[1].read_only);

        let dual = merged.iter().find(|p| p.id == "dual-review").unwrap();
        assert_eq!(dual.name, "Dual Review");

        let user_trio = merged.iter().find(|p| p.id == "user-trio").unwrap();
        assert_eq!(user_trio.name, "User Trio");

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&project);
    }
}
