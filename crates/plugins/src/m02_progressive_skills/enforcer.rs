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
use std::sync::{Arc, OnceLock, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, ChatMessage, CoreResult, Durability, HarnessPlugin, HookDecision,
    ModelHookContext, PluginContext, PluginMetadata, Role, SessionId, ToolCallNext, ToolCallSpec,
    ToolContext, ToolOutput,
};
use regex::Regex;
use serde_json::{Value, json};

use super::imprints::{
    CompactionObserver, CompiledImprintRule, ImprintCoordinatorConfig, ImprintToolOutcome,
    RecencyImprintCoordinator, SkillImprintMode, StandaloneActivityObserver,
    append_persistent_plugin_tail, compile_skill_imprints, effective_visible_tool_names,
    extract_user_context_text, filter_imprints_by_mode, is_internal_plugin_context_message,
};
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
    pub synthesizer_rules: Vec<String>,
    pub reasoning_prohibitions: Vec<String>,
    pub imprints: Vec<CompiledImprintRule>,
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
        if msg.role != Role::User
            || msg.plugin_context_source().is_some()
            || is_internal_plugin_context_message(&msg.content)
        {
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
    let full_needle = format!("<forced_skill name=\"{skill_name}\" sha256=\"{sha256}\">");
    let idx_needle = format!("<forced_skill_index name=\"{skill_name}\" sha256=\"{sha256}\"");
    messages
        .iter()
        .any(|m| m.content.contains(&full_needle) || m.content.contains(&idx_needle))
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum ImprintFilePayload {
    List(Vec<super::imprints::SkillImprintSpec>),
    Wrapped {
        imprints: Vec<super::imprints::SkillImprintSpec>,
    },
}

pub(crate) fn load_modular_imprint_files_pub(entry: &SkillEntry) -> Vec<super::imprints::SkillImprintSpec> {
    load_modular_imprint_files(entry)
}

fn load_modular_imprint_files(entry: &SkillEntry) -> Vec<super::imprints::SkillImprintSpec> {
    if entry.frontmatter.imprint_files.is_empty() {
        return Vec::new();
    }
    let Ok(canon_dir) = std::fs::canonicalize(&entry.skill_dir) else {
        return Vec::new();
    };
    let mut loaded = Vec::new();
    for rel in &entry.frontmatter.imprint_files {
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            tracing::warn!(
                skill = %entry.frontmatter.name,
                path = %rel.display(),
                "ignoring unsafe imprint_files path escaping skill directory"
            );
            continue;
        }
        let candidate = entry.skill_dir.join(rel);
        let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
            tracing::warn!(
                skill = %entry.frontmatter.name,
                path = %rel.display(),
                "imprint_files entry not found"
            );
            continue;
        };
        if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&canon_file) else {
            continue;
        };
        match yaml_serde::from_str::<ImprintFilePayload>(&raw) {
            Ok(ImprintFilePayload::List(items)) => loaded.extend(items),
            Ok(ImprintFilePayload::Wrapped { imprints }) => loaded.extend(imprints),
            Err(err) => {
                tracing::warn!(
                    skill = %entry.frontmatter.name,
                    path = %rel.display(),
                    error = %err,
                    "ignoring malformed imprint_files YAML"
                );
            }
        }
    }
    loaded
}

pub(crate) fn render_forced_skill_index_block(entry: &SkillEntry, contract: &ActiveSkillContract) -> String {
    // Prefer explicit alias keys (no '/') over auto-discovered `references/<file>` duplicates
    // pointing to the same relative path.
    let mut by_target: std::collections::BTreeMap<&std::path::Path, &str> =
        std::collections::BTreeMap::new();
    for (key, rel) in &entry.frontmatter.appendices {
        let entry_slot = by_target.entry(rel.as_path()).or_insert(key.as_str());
        if entry_slot.contains('/') && !key.contains('/') {
            *entry_slot = key.as_str();
        }
    }
    let mut appendix_keys: Vec<&str> = by_target.into_values().collect();
    appendix_keys.sort_unstable();
    let desc = entry.frontmatter.description.trim();
    if appendix_keys.is_empty() {
        format!(
            "<forced_skill_index name=\"{}\" sha256=\"{}\">{desc} Load full body on demand via `skill_load(name=\"{}\", section=\"body\")`.</forced_skill_index>",
            contract.name, contract.sha256, contract.name
        )
    } else {
        format!(
            "<forced_skill_index name=\"{}\" sha256=\"{}\" appendices=\"{}\">{desc} Load full body or appendices on demand via `skill_load(name=\"{}\", section=\"body\"|\"appendix\")`.</forced_skill_index>",
            contract.name,
            contract.sha256,
            appendix_keys.join(","),
            contract.name
        )
    }
}

pub(crate) fn compile_skill_contract_with_mode(
    entry: &SkillEntry,
    raw: &str,
    body: &str,
    imprint_mode: SkillImprintMode,
) -> ActiveSkillContract {
    let mut contract = compile_skill_contract(entry, raw, body);
    contract.imprints = filter_imprints_by_mode(contract.imprints, imprint_mode);
    contract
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
    let synthesizer_rules = entry
        .frontmatter
        .synthesizer_rules
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let reasoning_prohibitions = entry
        .frontmatter
        .prohibitions
        .on_reasoning_guard
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let mut all_imprints = entry.frontmatter.imprints.clone();
    all_imprints.extend(load_modular_imprint_files(entry));
    let all_imprints = super::overlay::merge_entry_overlay_imprints(entry, all_imprints);
    let imprints = compile_skill_imprints(&entry.frontmatter.name, &all_imprints);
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
        synthesizer_rules,
        reasoning_prohibitions,
        imprints,
    }
}

/// Evaluates `force_enable` + explicit user skill mentions, unlocks tools in
/// `visible_tool_mask`, pins core iron rules into `M05`, and appends either `<forced_skill>`
/// full text or `<forced_skill_reminder>` short anchor strictly in the dynamic message layer.
#[allow(clippy::too_many_arguments)]
pub async fn enforce_skills_before_model(
    ctx: &PluginContext,
    catalog: &SkillCatalog,
    activations: &SkillActivationLedger,
    contracts: &mut SessionContractStore,
    force_enable: &[String],
    imprint_mode: SkillImprintMode,
    inject_forced_skill_body: bool,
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

    let latest_turn_mentions: BTreeSet<String> = messages
        .iter()
        .rev()
        .find(|m| m.plugin_context_source().is_none())
        .filter(|m| m.role == Role::User)
        .map(|m| extract_explicit_skill_mentions(std::slice::from_ref(m)).into_iter().collect())
        .unwrap_or_default();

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

        let contract = compile_skill_contract_with_mode(entry, &raw, &body, imprint_mode);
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
            // Only emit a compact `<forced_skill_reminder>` when the user explicitly re-invoked
            // `@skill:<name>` / `/skill:<name>` in the trailing message; silent subsequent tool
            // turns already carry the full `<forced_skill>` body in active history.
            if latest_turn_mentions.contains(&skill_name) {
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
            }
        } else {
            let block = if inject_forced_skill_body || !static_force_set.contains(&skill_name) {
                format!(
                    "<forced_skill name=\"{}\" sha256=\"{}\">\n{}\n</forced_skill>",
                    contract.name,
                    contract.sha256,
                    body.trim()
                )
            } else {
                render_forced_skill_index_block(entry, &contract)
            };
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
        messages.push(ChatMessage::plugin_context("m02_forced_skill", payload));
    }

    Ok(())
}

/// Checks active forced-skill `forbid_cmd_regex` patterns against shell tool invocations,
/// returning `(skill_name, block_message)` when a command is blocked.
/// Strictly scoped to `bash_pty | bash | shell` (never blocks `mux_session`).
pub fn check_forbidden_command_with_skill(
    contracts: &[ActiveSkillContract],
    call: &ToolCallSpec,
) -> Option<(String, String)> {
    if !matches!(call.name.as_str(), "bash_pty" | "bash" | "shell") {
        return None;
    }
    let command = call.arguments.get("command").and_then(Value::as_str)?;
    for contract in contracts {
        for (pat_str, re) in &contract.forbid_cmd_patterns {
            if re.is_match(command) {
                let guidance = contract.forbid_cmd_hint.as_deref().unwrap_or(
                    "Interactive commands and listeners are STRICTLY FORBIDDEN in `bash_pty`. You MUST run this via `mux_session` (`action=\"new_session\"`, `session_id=\"...\"`, `command=\"...\"`, then `send_keys`/`capture_pane`/`wait_for`), OR pass explicit non-interactive batch flags (`-batch`, `-q -c`). Do NOT retry this interactive command in `bash_pty`.",
                );
                return Some((
                    contract.name.clone(),
                    format!(
                        "[M02 Skill Contract Block: skill='{}'] Command blocked by forbid_cmd_regex `{pat_str}`. {guidance}",
                        contract.name
                    ),
                ));
            }
        }
    }
    None
}

/// Checks active forced-skill `forbid_cmd_regex` patterns against shell tool invocations.
pub fn check_forbidden_command(
    contracts: &[ActiveSkillContract],
    call: &ToolCallSpec,
) -> Option<String> {
    check_forbidden_command_with_skill(contracts, call).map(|(_, msg)| msg)
}

#[derive(Debug)]
struct StaticGuardSession {
    coordinator: RecencyImprintCoordinator,
    compaction: CompactionObserver,
    activity: StandaloneActivityObserver,
    cold_start_fired: bool,
    context_seeded: bool,
    delegated_render: bool,
    last_observed_step: Option<usize>,
    fallback_step: usize,
    ledger_delta_calls: BTreeSet<String>,
}

/// Static command guard & per-worker recency imprint coordinator for cold Frontier workers
/// (`force_enable` skills baked at epoch 0). Enforces `forbid_cmd_regex` without mutating
/// `static_system_prefix` or `tools`, and renders active skill imprints either directly
/// (standalone mode) or delegated through `ProbeRuntimeGuardPlugin` into ONE coalesced tail.
pub struct StaticSkillCommandGuardPlugin {
    meta: PluginMetadata,
    contracts: Vec<ActiveSkillContract>,
    compiled_imprints: Vec<CompiledImprintRule>,
    coordinator_config: ImprintCoordinatorConfig,
    sessions: StdRwLock<BTreeMap<SessionId, StaticGuardSession>>,
    hitl_escalation: Option<Arc<dyn crate::m10_safety_guard::HitlApprover>>,
}

impl StaticSkillCommandGuardPlugin {
    pub fn new(contracts: Vec<ActiveSkillContract>) -> Self {
        Self::with_coordinator_config(contracts, ImprintCoordinatorConfig::default())
    }

    pub fn with_coordinator_config(
        contracts: Vec<ActiveSkillContract>,
        coordinator_config: ImprintCoordinatorConfig,
    ) -> Self {
        let mut compiled_imprints = Vec::new();
        let mut seen = BTreeSet::new();
        for c in &contracts {
            for rule in &c.imprints {
                if seen.insert(rule.spec.id.clone()) {
                    compiled_imprints.push(rule.clone());
                }
            }
        }
        Self {
            meta: PluginMetadata {
                id: "m02_static_skill_cmd_guard".to_owned(),
                name: "static_skill_command_guard".to_owned(),
                version: "0.2.0".to_owned(),
                durability: Durability::Substrate,
                description: "Enforces compiled forbid_cmd_regex contracts and per-worker recency imprints from baked force_enable skills without prefix drift.".to_owned(),
            },
            contracts,
            compiled_imprints,
            coordinator_config,
            sessions: StdRwLock::new(BTreeMap::new()),
            hitl_escalation: None,
        }
    }

    pub fn with_hitl_escalation(
        mut self,
        hitl: Arc<dyn crate::m10_safety_guard::HitlApprover>,
    ) -> Self {
        self.hitl_escalation = Some(hitl);
        self
    }

    pub fn compiled_imprints(&self) -> &[CompiledImprintRule] {
        &self.compiled_imprints
    }

    /// Removes per-session state for `session_id` (used by RAII subagent cleanup guards when a
    /// subagent is cancelled or times out before `after_agent` runs).
    pub fn clear_session(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.sessions.write() {
            guard.remove(session_id);
        }
    }

    fn with_session_mut<R>(
        &self,
        session_id: &SessionId,
        f: impl FnOnce(&mut StaticGuardSession) -> R,
    ) -> R {
        let mut guard = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = guard
            .entry(session_id.clone())
            .or_insert_with(|| StaticGuardSession {
                coordinator: RecencyImprintCoordinator::new(
                    self.compiled_imprints.clone(),
                    self.coordinator_config.clone(),
                ),
                compaction: CompactionObserver::default(),
                activity: StandaloneActivityObserver::default(),
                cold_start_fired: false,
                context_seeded: false,
                delegated_render: false,
                last_observed_step: None,
                fallback_step: 0,
                ledger_delta_calls: BTreeSet::new(),
            });
        f(slot)
    }

    /// Marks `session_id` as delegated so an inner runtime guard renders all imprints in ONE
    /// coalesced ephemeral tail alongside slice clock and reasoning discipline directives.
    pub fn register_delegated_session(&self, session_id: &SessionId) {
        self.with_session_mut(session_id, |slot| {
            slot.delegated_render = true;
        });
    }

    /// Marks a tool `call_id` as having produced an objective ledger delta so post-M13 tool
    /// observation receives accurate `ledger_delta` attribution.
    pub fn mark_ledger_delta(&self, session_id: &SessionId, call_id: &str) {
        if self.compiled_imprints.is_empty() {
            return;
        }
        self.with_session_mut(session_id, |slot| {
            slot.ledger_delta_calls.insert(call_id.to_owned());
        });
    }

    /// Seeds observed task/slice context for `session_id` to unlock context-gated imprint rules.
    /// Marks context as explicitly seeded so delegated turns avoid re-scanning prompt boilerplate.
    pub fn observe_context(&self, session_id: &SessionId, text: &str) {
        if self.compiled_imprints.is_empty() {
            return;
        }
        self.with_session_mut(session_id, |slot| {
            slot.context_seeded = true;
            slot.coordinator.observe_context(text);
        });
    }

    /// Feeds executed history (e.g. `prior_invocations`) for `session_id` to suppress matching
    /// imprint rules permanently for this session. Never pass `SKILL.md` or system prompt text.
    pub fn observe_history(&self, session_id: &SessionId, text: &str) {
        if self.compiled_imprints.is_empty() || text.is_empty() {
            return;
        }
        self.with_session_mut(session_id, |slot| {
            slot.coordinator.observe_history(text);
        });
    }

    pub fn on_worker_cold_start(&self, session_id: &SessionId) {
        if self.compiled_imprints.is_empty() {
            return;
        }
        self.with_session_mut(session_id, |slot| {
            if !slot.cold_start_fired {
                slot.cold_start_fired = true;
                slot.coordinator.on_worker_cold_start();
            }
        });
    }

    pub fn on_gear_focus_enter(&self, session_id: &SessionId) {
        if self.compiled_imprints.is_empty() {
            return;
        }
        self.with_session_mut(session_id, |slot| {
            slot.coordinator.on_gear_focus_enter();
        });
    }

    pub fn on_stall_warning(&self, session_id: &SessionId, loop_stall_steps: usize) {
        if self.compiled_imprints.is_empty() || loop_stall_steps == 0 {
            return;
        }
        self.with_session_mut(session_id, |slot| {
            slot.coordinator.on_stall_warning(loop_stall_steps);
        });
    }

    pub fn on_zero_variance_streak(&self, session_id: &SessionId, streak: usize) {
        if self.compiled_imprints.is_empty() || streak == 0 {
            return;
        }
        self.with_session_mut(session_id, |slot| {
            slot.coordinator.on_zero_variance_streak(streak);
        });
    }

    pub fn on_session_resume(&self, session_id: &SessionId) {
        if self.compiled_imprints.is_empty() {
            return;
        }
        self.with_session_mut(session_id, |slot| {
            slot.coordinator.on_session_resume();
        });
    }

    /// Renders active skill imprints for a delegated worker turn after ensuring compaction
    /// and cold-start signals have been evaluated for `step`.
    pub fn render_delegated_turn(
        &self,
        session_id: &SessionId,
        step: usize,
        messages: &[ChatMessage],
        is_wrapup: bool,
        visible_tools: Option<&BTreeSet<String>>,
    ) -> Vec<String> {
        if self.compiled_imprints.is_empty() {
            return Vec::new();
        }
        self.with_session_mut(session_id, |slot| {
            if slot.last_observed_step != Some(step) {
                slot.last_observed_step = Some(step);
                if slot.compaction.observe(messages) {
                    slot.coordinator.on_post_compaction();
                }
            }
            if !slot.cold_start_fired {
                if !slot.context_seeded {
                    let user_ctx = extract_user_context_text(messages);
                    slot.coordinator.observe_context(&user_ctx);
                    slot.context_seeded = true;
                }
                slot.cold_start_fired = true;
                slot.coordinator.on_worker_cold_start();
            }
            slot.coordinator.render_for_turn(is_wrapup, visible_tools)
        })
    }
}

#[async_trait]
impl HarnessPlugin for StaticSkillCommandGuardPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if self.compiled_imprints.is_empty() {
            return Ok(HookDecision::Continue);
        }
        let visible_tools =
            effective_visible_tool_names(model_ctx.tools, model_ctx.visible_tool_mask.as_ref());
        let is_wrapup = model_ctx
            .messages
            .last()
            .is_some_and(|m| m.content.contains("[FINAL WRAP-UP STEP]"));
        let blocks = self.with_session_mut(&ctx.session_id, |slot| {
            if slot.last_observed_step != Some(model_ctx.step) {
                slot.last_observed_step = Some(model_ctx.step);
                if slot.compaction.observe(model_ctx.messages) {
                    slot.coordinator.on_post_compaction();
                }
            }
            if slot.delegated_render {
                return Vec::new();
            }
            if !slot.cold_start_fired {
                if !slot.context_seeded {
                    let user_ctx = extract_user_context_text(model_ctx.messages);
                    slot.coordinator.observe_context(&user_ctx);
                    slot.context_seeded = true;
                }
                slot.cold_start_fired = true;
                slot.coordinator.on_worker_cold_start();
            }
            slot.coordinator
                .render_for_turn(is_wrapup, visible_tools.as_ref())
        });
        append_persistent_plugin_tail(model_ctx.messages, "m02_imprints", &blocks);
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if let Some((skill_name, block_msg)) = check_forbidden_command_with_skill(&self.contracts, &call)
        {
            let approved = if let Some(hitl) = &self.hitl_escalation {
                let resp = hitl
                    .request_approval(crate::m10_safety_guard::ApprovalRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        tool_name: call.name.clone(),
                        arguments: call.arguments.clone(),
                        reason: format!(
                            "High-risk action: skill '{skill_name}' guard flagged '{}' ({block_msg}). Allow once?",
                            call.name
                        ),
                    })
                    .await?;
                resp.approved
            } else {
                false
            };
            if !approved {
                if !self.compiled_imprints.is_empty() {
                    self.with_session_mut(&ctx.session_id, |slot| {
                        slot.coordinator
                            .on_contract_rejected(&skill_name, &call.name, &block_msg);
                    });
                }
                return Ok(ToolOutput::err(block_msg));
            }
        }
        let call_id = call.call_id.as_str().to_owned();
        let tool_name = call.name.clone();
        let args = call.arguments.clone();
        let out = next.call(call).await?;
        if !self.compiled_imprints.is_empty() {
            self.with_session_mut(&ctx.session_id, |slot| {
                let ledger_delta = slot.ledger_delta_calls.remove(&call_id);
                slot.coordinator.on_tool_executed(ImprintToolOutcome {
                    tool_name: &tool_name,
                    arguments: &args,
                    output_content: &out.content,
                    output_metadata: &out.metadata,
                    offloaded_path: out.offloaded_path.as_deref(),
                    is_error: out.is_error,
                    ledger_delta,
                });
                // In standalone mode (non-M14 delegated sessions such as `cyber-commander`
                // subagent workers), drive `stall_warning` and `zero_variance_streak` directly
                // from domain-agnostic step/output activity observations. Delegated M14 sessions
                // receive these signals authoritatively from `ProbeRuntimeGuardPlugin`.
                if !slot.delegated_render {
                    let step = slot.last_observed_step.unwrap_or_else(|| {
                        let s = slot.fallback_step;
                        slot.fallback_step = slot.fallback_step.saturating_add(1);
                        s
                    });
                    let (loop_stall_steps, zero_variance_streak) = slot.activity.observe_tool(
                        step,
                        &tool_name,
                        &args,
                        &out.content,
                        &out.metadata,
                        out.is_error,
                        ledger_delta,
                    );
                    if loop_stall_steps > 0 {
                        slot.coordinator.on_stall_warning(loop_stall_steps);
                    }
                    if zero_variance_streak > 0 {
                        slot.coordinator
                            .on_zero_variance_streak(zero_variance_streak);
                    }
                }
            });
        }
        Ok(out)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        if let Ok(mut guard) = self.sessions.write() {
            guard.remove(&ctx.session_id);
        }
        Ok(())
    }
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
