//! Deterministic forced-skill contract enforcer for `M02`.
//!
//! Guarantees:
//! - Activates skills configured via scenario `force_enable` OR explicit operator callouts
//!   (`@skill:<name>`, `/skill:<name>`) in genuine `Role::User` messages after stripping
//!   fenced code blocks, pasted blocks, and embedded external file dumps.
//! - Zero KV-cache prefix breakage: NEVER mutates `static_system_prefix`; injects either
//!   `<forced_skill name="..." sha256="...">` (first time or after M05 compaction pruned it)
//!   or a compact ~40-token `<forced_skill_reminder ...>` (when `sha256` is still live in
//!   active messages) in the dynamic message layer.
//! - Pins core iron rules into `M05` compaction-immune `pinned_constraints`.
//! - Enforces optional YAML frontmatter contracts: `unlock_tools`, `forbid_cmd_regex`,
//!   `on_stop_check`, and propagates active iron rules into `spawn_subagent`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use qioqio_core::{
    ChatMessage, CoreResult, PluginContext, Role, SessionId, ToolCallSpec,
};
use regex::Regex;
use serde_json::{Value, json};

use super::rules::parse_skill_md;
use super::sha256::sha256_hex;
use super::telemetry::{SkillActivation, SkillActivationLedger};
use super::{SkillCatalog, SkillEntry, SkillFrontmatter};

#[derive(Clone, Debug)]
pub struct ActiveSkillContract {
    pub name: String,
    pub sha256: String,
    pub unlock_tools: Vec<String>,
    pub forbid_cmd_patterns: Vec<(String, Regex)>,
    pub forbid_cmd_hint: Option<String>,
    pub on_stop_check: Vec<String>,
    pub iron_rules: Vec<String>,
    pub reasoning_prohibitions: Vec<String>,
}

#[derive(Default, Debug)]
pub struct SessionContractStore {
    sessions: BTreeMap<SessionId, BTreeMap<String, ActiveSkillContract>>,
}

impl SessionContractStore {
    pub fn upsert(&mut self, session_id: &SessionId, contract: ActiveSkillContract) {
        self.sessions
            .entry(session_id.clone())
            .or_default()
            .insert(contract.name.clone(), contract);
    }

    pub fn active_for_session(&self, session_id: &SessionId) -> Vec<ActiveSkillContract> {
        self.sessions
            .get(session_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn active_names(&self, session_id: &SessionId) -> Vec<String> {
        self.sessions
            .get(session_id)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear_session(&mut self, session_id: &SessionId) {
        self.sessions.remove(session_id);
    }

    pub(super) fn retain_catalogued(&mut self, session_id: &SessionId, catalog: &SkillCatalog) {
        if let Some(contracts) = self.sessions.get_mut(session_id) {
            contracts.retain(|name, _| catalog.skills.contains_key(name));
        }
    }
}

fn re_fenced_code() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)```.*?```").expect("fenced re"))
}

fn re_embedded_file_block() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?is)<(?:file_content|referenced_file|file|tool_output|pasted|attachment|untrusted_data)\b[^>]*>.*?</(?:file_content|referenced_file|file|tool_output|pasted|attachment|untrusted_data)>",
        )
        .expect("embedded block re")
    })
}

fn re_paste_capsule() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)\[pasted[^\]]*\].*?(?:\[/pasted\]|$)").expect("paste capsule re")
    })
}

fn re_skill_mention() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:^|[\s(（\[])(?:@skill:|/skill:)([A-Za-z0-9][A-Za-z0-9_-]{0,63})\b")
            .expect("skill mention re")
    })
}

/// Strips fenced code blocks, pasted capsules, embedded external file XML tags, and
/// block-quoted lines so untrusted target content cannot spoof `@skill:` / `/skill:`.
pub fn strip_untrusted_user_blocks(raw: &str) -> String {
    let s1 = re_fenced_code().replace_all(raw, " ");
    let s2 = re_embedded_file_block().replace_all(&s1, " ");
    let s3 = re_paste_capsule().replace_all(&s2, " ");
    let mut kept_lines = Vec::new();
    for line in s3.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('>')
            || trimmed.starts_with("<forced_skill")
            || trimmed.starts_with("<harness_hud")
        {
            continue;
        }
        kept_lines.push(line);
    }
    kept_lines.join("\n")
}

/// Extracts explicit `@skill:<name>` and `/skill:<name>` mentions exclusively from
/// genuine `Role::User` frames (ignoring tool outputs, assistant text, and pasted blocks).
pub fn extract_explicit_skill_mentions(messages: &[ChatMessage]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for msg in messages {
        if msg.role != Role::User {
            continue;
        }
        let cleaned = strip_untrusted_user_blocks(&msg.content);
        for cap in re_skill_mention().captures_iter(&cleaned) {
            if let Some(m) = cap.get(1) {
                let name = m.as_str().trim().to_owned();
                if !name.is_empty() && seen.insert(name.clone()) {
                    out.push(name);
                }
            }
        }
    }
    out
}

/// Extracts concise core iron rules from frontmatter `iron_rules` (or fallback MUST/NEVER lines).
pub fn extract_iron_rules(fm: &SkillFrontmatter, body: &str) -> Vec<String> {
    if !fm.iron_rules.is_empty() {
        return fm
            .iron_rules
            .iter()
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty())
            .take(8)
            .collect();
    }
    let mut out = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim().trim_start_matches(['-', '*', ' ']).trim();
        if trimmed.len() < 12 || trimmed.len() > 240 {
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper.contains("MUST ")
            || upper.contains("NEVER ")
            || trimmed.contains("严禁")
            || trimmed.contains("必须")
        {
            out.push(trimmed.to_owned());
            if out.len() >= 6 {
                break;
            }
        }
    }
    out
}

/// Returns `true` when the full `<forced_skill name="..." sha256="...">` body with matching
/// `sha256` is already present in active conversation messages (not pruned by M05 compaction).
pub fn messages_contain_forced_skill_sha(messages: &[ChatMessage], skill_name: &str, sha256: &str) -> bool {
    let needle = format!("<forced_skill name=\"{skill_name}\" sha256=\"{sha256}\">");
    messages.iter().any(|m| m.content.contains(&needle))
}

pub(crate) fn compile_skill_contract(entry: &SkillEntry, raw: &str, body: &str) -> ActiveSkillContract {
    let sha256 = sha256_hex(raw.as_bytes());
    let mut compiled = Vec::new();
    for pat in &entry.frontmatter.forbid_cmd_regex {
        let trimmed = pat.trim();
        if trimmed.is_empty() {
            continue;
        }
        match Regex::new(trimmed) {
            Ok(re) => compiled.push((trimmed.to_owned(), re)),
            Err(err) => {
                tracing::warn!(
                    skill = %entry.frontmatter.name,
                    pattern = %trimmed,
                    error = %err,
                    "ignoring invalid forbid_cmd_regex in SKILL.md"
                );
            }
        }
    }
    let iron_rules = extract_iron_rules(&entry.frontmatter, body);
    let reasoning_prohibitions = entry
        .frontmatter
        .prohibitions
        .on_reasoning_guard
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    ActiveSkillContract {
        name: entry.frontmatter.name.clone(),
        sha256,
        unlock_tools: entry.frontmatter.unlock_tools.clone(),
        forbid_cmd_patterns: compiled,
        forbid_cmd_hint: entry
            .frontmatter
            .forbid_cmd_hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        on_stop_check: entry.frontmatter.on_stop_check.clone(),
        iron_rules,
        reasoning_prohibitions,
    }
}

/// Evaluates `force_enable` + explicit user skill mentions, unlocks tools in
/// `visible_tool_mask`, pins core iron rules into `M05`, and appends either `<forced_skill>`
/// full text or `<forced_skill_reminder>` short anchor strictly in the dynamic message layer.
pub async fn enforce_skills_before_model(
    ctx: &PluginContext,
    catalog: &SkillCatalog,
    activations: &SkillActivationLedger,
    contracts: &mut SessionContractStore,
    force_enable: &[String],
    messages: &mut Vec<ChatMessage>,
    visible_tool_mask: &mut Option<BTreeSet<String>>,
) -> CoreResult<()> {
    let mut requested: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut static_force_set = BTreeSet::new();

    for name in force_enable {
        let t = name.trim();
        if !t.is_empty() {
            static_force_set.insert(t.to_owned());
            if seen.insert(t.to_owned()) {
                requested.push(t.to_owned());
            }
        }
    }
    for name in contracts.active_names(&ctx.session_id) {
        if seen.insert(name.clone()) {
            requested.push(name);
        }
    }
    for name in extract_explicit_skill_mentions(messages) {
        if seen.insert(name.clone()) {
            requested.push(name);
        }
    }

    if requested.is_empty() {
        return Ok(());
    }

    let mut static_prefix_blocks = Vec::new();
    let mut dynamic_blocks = Vec::new();
    for skill_name in requested {
        let Some(entry) = catalog.skills.get(&skill_name) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&entry.skill_md_path) else {
            continue;
        };
        let Ok((_fm, body)) = parse_skill_md(&raw) else {
            continue;
        };

        let contract = compile_skill_contract(entry, &raw, &body);
        if let Some(mask) = visible_tool_mask.as_mut() {
            for tool_name in &contract.unlock_tools {
                if !tool_name.trim().is_empty() {
                    mask.insert(tool_name.trim().to_owned());
                }
            }
        }

        let already_in_context =
            messages_contain_forced_skill_sha(messages, &contract.name, &contract.sha256);

        if already_in_context {
            let short_sha = &contract.sha256[..contract.sha256.len().min(12)];
            let unlocked = if contract.unlock_tools.is_empty() {
                "none".to_owned()
            } else {
                contract.unlock_tools.join(",")
            };
            dynamic_blocks.push(format!(
                "<forced_skill_reminder name=\"{}\" sha256=\"{short_sha}\">Contract active (unlocked={unlocked}; obey pinned iron rules).</forced_skill_reminder>",
                contract.name
            ));
        } else {
            let block = format!(
                "<forced_skill name=\"{}\" sha256=\"{}\">\n{}\n</forced_skill>",
                contract.name,
                contract.sha256,
                body.trim()
            );
            // Profile-level `force_enable` skills are static for the entire session, so placing
            // them right after the leading Stage 1 skill index lets provider KV caches reuse them
            // across all turns instead of re-tokenizing the full skill body un-cached at the tail.
            if static_force_set.contains(&skill_name) {
                static_prefix_blocks.push(block);
            } else {
                dynamic_blocks.push(block);
            }
            for rule in &contract.iron_rules {
                let pinned_line = format!("[PINNED][skill:{}] {rule}", contract.name);
                let _ = ctx.session.pin_constraint(pinned_line).await;
            }
            activations.record(
                &ctx.session_id,
                SkillActivation {
                    skill_name: contract.name.clone(),
                    content_sha256: contract.sha256.clone(),
                    is_builtin: activations.is_builtin_path(&entry.skill_md_path),
                    pinned: entry.frontmatter.pinned,
                    skill_md_path: entry.skill_md_path.clone(),
                    loads: 1,
                },
            );
        }

        contracts.upsert(&ctx.session_id, contract);
    }

    if !static_prefix_blocks.is_empty() {
        let insert_idx = if messages.first().is_some_and(|m| {
            m.role == Role::System
                && (m.content.contains("[Available Skills")
                    || m.content.contains("[AGENTS.md Map"))
        }) {
            1
        } else {
            0
        };
        messages.insert(insert_idx, ChatMessage::system(static_prefix_blocks.join("\n")));
    }

    if !dynamic_blocks.is_empty() {
        let payload = dynamic_blocks.join("\n");
        messages.push(ChatMessage::user(payload));
    }

    Ok(())
}

/// Checks active forced-skill `forbid_cmd_regex` patterns against shell tool invocations.
pub fn check_forbidden_command(
    contracts: &[ActiveSkillContract],
    call: &ToolCallSpec,
) -> Option<String> {
    if !matches!(call.name.as_str(), "bash_pty" | "bash" | "shell") {
        return None;
    }
    let command = call.arguments.get("command").and_then(Value::as_str)?;
    for contract in contracts {
        for (pat_str, re) in &contract.forbid_cmd_patterns {
            if re.is_match(command) {
                let guidance = contract.forbid_cmd_hint.as_deref().unwrap_or(
                    "Interactive commands and listeners are STRICTLY FORBIDDEN in `bash_pty`. You MUST run this via `mux_session` (`action=\"new_session\"`, `id=\"...\"`, `command=\"...\"`, then `send_keys`/`capture_pane`/`wait_for`), OR pass explicit non-interactive batch flags (`-batch`, `-q -c`). Do NOT retry this interactive command in `bash_pty`.",
                );
                return Some(format!(
                    "[M02 Skill Contract Block: skill='{}'] Command blocked by forbid_cmd_regex `{pat_str}`. {guidance}",
                    contract.name
                ));
            }
        }
    }
    None
}

/// Propagates active forced-skill core iron rules into `spawn_subagent` `context_notes`.
pub fn propagate_iron_rules_to_subagent(
    contracts: &[ActiveSkillContract],
    call: &mut ToolCallSpec,
) {
    if call.name != "spawn_subagent" {
        return;
    }
    let mut rules = Vec::new();
    for c in contracts {
        for rule in &c.iron_rules {
            rules.push(format!("[skill:{}] {rule}", c.name));
        }
    }
    if rules.is_empty() {
        return;
    }
    let addendum = format!("[Forced Skill Iron Rules]\n{}", rules.join("\n"));
    if let Value::Object(map) = &mut call.arguments {
        match map.get_mut("context_notes") {
            Some(Value::String(existing)) => {
                if !existing.contains("[Forced Skill Iron Rules]") {
                    if !existing.is_empty() {
                        existing.push_str("\n\n");
                    }
                    existing.push_str(&addendum);
                }
            }
            _ => {
                map.insert("context_notes".to_owned(), json!(addendum));
            }
        }
    }
}
