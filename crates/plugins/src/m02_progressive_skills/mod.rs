pub mod enforcer;
pub mod imprints;
pub mod overlay;
pub mod rules;
pub mod sha256;
pub mod telemetry;
pub mod tool;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_contracts;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, ChatMessage, CoreResult, Durability, HarnessPlugin,
    HookDecision, ModelHookContext, PluginContext, PluginMetadata, SessionId, StopContext, Tool,
    ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_tools::mux_session::INTERACTIVE_TERMINAL_RULE;
use qioqio_tools::rule_globs::RuleDoc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::error::PluginResult;

pub use enforcer::{
    ActiveSkillContract, SessionContractStore, StaticSkillCommandGuardPlugin,
    check_forbidden_command, check_forbidden_command_with_skill, extract_explicit_skill_mentions,
    extract_iron_rules, messages_contain_forced_skill_sha, propagate_iron_rules_to_subagent,
    strip_untrusted_user_blocks,
};
use enforcer::{compile_skill_contract_with_mode, render_forced_skill_index_block};
pub use imprints::{
    CompactionObserver, CompiledImprintRule, DEFAULT_COOLDOWN_TURNS, DEFAULT_DECAY_TURNS,
    DEFAULT_OUTPUT_SCAN_HEAD_BYTES, DEFAULT_OUTPUT_SCAN_TAIL_BYTES, DEFAULT_SUPPRESS_WINDOW_TURNS,
    ImprintCoordinatorConfig, ImprintPriority, ImprintRuleStateSnapshot, ImprintToolOutcome,
    ImprintTriggerSpec, RecencyImprintCoordinator, SkillImprintMode, SkillImprintSpec,
    StandaloneActivityObserver, SuppressionScope, append_ephemeral_tail,
    append_persistent_plugin_tail, compile_skill_imprints, effective_visible_tool_names,
    extract_user_context_text, filter_imprints_by_mode, strip_harness_injected_blocks,
};

pub use overlay::{
    load_compiled_imprints_with_overlays, load_overlay_imprints_for_dir, merge_imprint_specs,
    parse_imprint_yaml_file,
};
pub use rules::{
    DEFAULT_ECOSYSTEM_RULES_BUDGET_BYTES, ECOSYSTEM_RULE_PRIORITY, discover_skills,
    load_trusted_mcp_config, parse_skill_md,
};
pub use telemetry::{
    ImprintFireRecord, SkillActivation, SkillActivationLedger, SkillProtection,
    fingerprint_skill_md,
};
pub use tool::SkillLoadTool;

pub const PLUGIN_ID: &str = "m02_progressive_skills";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressiveSkillsConfig {
    pub skill_roots: Vec<PathBuf>,
    /// Optional trusted isolated overlay skill directories (higher precedence than `skill_roots`
    /// and builtin skills; trusted even under `quarantine_workspace_skills = true` as long as they
    /// reside outside untrusted workspace directories).
    #[serde(default)]
    pub overlay_roots: Vec<PathBuf>,
    pub agents_md_paths: Vec<PathBuf>,
    pub max_agents_md_lines: usize,
    pub max_agents_md_bytes: usize,
    pub max_index_skills: usize,
}

impl Default for ProgressiveSkillsConfig {
    fn default() -> Self {
        Self {
            skill_roots: vec![PathBuf::from(".agents/skills"), PathBuf::from("skills")],
            overlay_roots: Vec::new(),
            agents_md_paths: vec![PathBuf::from("AGENTS.md"), PathBuf::from("docs/AGENTS.md")],
            max_agents_md_lines: 100,
            max_agents_md_bytes: 8_192,
            max_index_skills: 64,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct M02PolicyOptions {
    pub untrusted_repo: bool,
    pub untrusted_scenarios: Vec<String>,
    pub ecosystem_rule_budget_bytes: usize,
    pub load_ecosystem_rules: bool,
    pub load_dynamic_glob_rules: bool,
    pub enforce_trusted_mcp_gate: bool,
    pub inject_interactive_terminal_rule: bool,
    #[serde(default)]
    pub force_enable: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imprint_only_skills: Vec<String>,
    #[serde(default)]
    pub quarantine_workspace_skills: bool,
    #[serde(default)]
    pub imprint_mode: SkillImprintMode,
    #[serde(default = "default_true")]
    pub inject_forced_skill_body: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_imprints_per_turn: Option<usize>,
}

impl Default for M02PolicyOptions {
    fn default() -> Self {
        Self {
            untrusted_repo: false,
            untrusted_scenarios: vec![
                "code-audit".to_owned(),
                "cyber".to_owned(),
                "pentest-ctf".to_owned(),
            ],
            ecosystem_rule_budget_bytes: DEFAULT_ECOSYSTEM_RULES_BUDGET_BYTES,
            load_ecosystem_rules: true,
            load_dynamic_glob_rules: true,
            enforce_trusted_mcp_gate: true,
            inject_interactive_terminal_rule: true,
            force_enable: Vec::new(),
            imprint_only_skills: Vec::new(),
            quarantine_workspace_skills: false,
            imprint_mode: SkillImprintMode::Full,
            inject_forced_skill_body: true,
            max_active_imprints_per_turn: None,
        }
    }
}

impl M02PolicyOptions {
    pub fn with_untrusted_repo(mut self, untrusted: bool) -> Self {
        self.untrusted_repo = untrusted;
        self
    }

    pub fn with_ecosystem_rule_budget(mut self, max_bytes: usize) -> Self {
        self.ecosystem_rule_budget_bytes = max_bytes;
        self
    }

    pub fn with_interactive_terminal_rule(mut self, enabled: bool) -> Self {
        self.inject_interactive_terminal_rule = enabled;
        self
    }

    pub fn with_force_enable(mut self, skills: Vec<String>) -> Self {
        self.force_enable = skills;
        self
    }

    pub fn with_imprint_only_skills(mut self, skills: Vec<String>) -> Self {
        self.imprint_only_skills = skills;
        self
    }

    pub fn with_quarantine_workspace_skills(mut self, enabled: bool) -> Self {
        self.quarantine_workspace_skills = enabled;
        self
    }

    pub fn with_imprint_mode(mut self, mode: SkillImprintMode) -> Self {
        self.imprint_mode = mode;
        self
    }

    pub fn with_inject_forced_skill_body(mut self, enabled: bool) -> Self {
        self.inject_forced_skill_body = enabled;
        self
    }

    pub fn with_max_active_imprints_per_turn(mut self, max_active: Option<usize>) -> Self {
        self.max_active_imprints_per_turn = max_active.filter(|&n| n > 0);
        self
    }
}

/// Structured runtime prohibitions declared in `SKILL.md` frontmatter and reinforced
/// dynamically by host guardrails when a matching runtime event occurs (zero free-text
/// body scraping, zero domain literals in Rust).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillProhibitions {
    /// Prohibitions reinforced on `ReasoningPhaseGuard` salvage retries and for the next `K`
    /// turns in the dynamic tail (`PrefixStabilityGuard` epoch 0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_reasoning_guard: Vec<String>,
}

impl SkillProhibitions {
    pub fn is_empty(&self) -> bool {
        self.on_reasoning_guard.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub triggers: Vec<String>,
    #[serde(default)]
    pub appendices: BTreeMap<String, PathBuf>,
    /// Optional `pinned: true` frontmatter flag: the skill is physically read-only for the
    /// curator and `/distill` patch mode (never modified, merged away, or archived).
    #[serde(default)]
    pub pinned: bool,
    /// Optional tools unlocked in `visible_tool_mask` while this skill is force-enforced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlock_tools: Vec<String>,
    /// Optional shell command regexes blocked while this skill is active.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid_cmd_regex: Vec<String>,
    /// Optional custom remediation guidance returned when `forbid_cmd_regex` blocks a command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forbid_cmd_hint: Option<String>,
    /// Optional stop-check identifiers enforced on `on_stop`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_stop_check: Vec<String>,
    /// Optional concise iron rules pinned into M05 and propagated to subagents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub iron_rules: Vec<String>,
    /// Optional domain planning rules baked into the stateless Synthesizer prefix at epoch 0.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub synthesizer_rules: Vec<String>,
    /// Optional structured runtime prohibitions reinforced on guard triggers.
    #[serde(default, skip_serializing_if = "SkillProhibitions::is_empty")]
    pub prohibitions: SkillProhibitions,
    /// Optional structured recency imprint cards triggered dynamically by runtime signals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imprints: Vec<SkillImprintSpec>,
    /// Optional relative YAML files inside the skill directory containing modular `SkillImprintSpec` cards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imprint_files: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    pub frontmatter: SkillFrontmatter,
    pub skill_dir: PathBuf,
    pub skill_md_path: PathBuf,
    /// Optional trusted overlay directories `<overlay_root>/<skill_name>` merged onto this skill's
    /// modular imprints and references without mutating builtin `SKILL.md`.
    pub overlay_dirs: Vec<PathBuf>,
}

#[derive(Debug, Default, Clone)]
pub struct SkillCatalog {
    pub skills: BTreeMap<String, SkillEntry>,
    pub agents_map: Option<(PathBuf, String)>,
}

#[derive(Debug, Default, Clone)]
struct M02RuntimeState {
    effective_untrusted: bool,
    ecosystem_rules_bundle: Option<String>,
    dynamic_rules: Vec<RuleDoc>,
}

#[derive(Debug, Default)]
struct SessionImprintState {
    coordinator: RecencyImprintCoordinator,
    compaction: CompactionObserver,
    activity: StandaloneActivityObserver,
    cold_start_fired: bool,
    pending_session_resume: bool,
    last_observed_step: Option<usize>,
    fallback_step: usize,
}

pub type DisabledSkillsLoader = Arc<dyn Fn(&Path) -> BTreeSet<String> + Send + Sync>;

pub struct ProgressiveSkillsPlugin {
    meta: PluginMetadata,
    config: ProgressiveSkillsConfig,
    policy_options: M02PolicyOptions,
    untrusted_flag: AtomicBool,
    live_quarantine_workspace_skills: AtomicBool,
    live_force_enable: StdRwLock<Vec<String>>,
    live_imprint_only_skills: StdRwLock<Vec<String>>,
    policy_dirty: AtomicBool,
    catalog: Arc<RwLock<SkillCatalog>>,
    runtime: Arc<RwLock<M02RuntimeState>>,
    activations: Arc<SkillActivationLedger>,
    contracts: Arc<RwLock<SessionContractStore>>,
    unlocked_tools_cache: StdRwLock<BTreeMap<SessionId, BTreeSet<String>>>,
    imprints: StdRwLock<BTreeMap<SessionId, SessionImprintState>>,
    /// When set, `before_agent` keeps this skills snapshot instead of re-scanning, so a
    /// skill written mid-session (e.g. `/distill`) only enters the index at the next
    /// session boundary and the KV-cache prefix stays byte-stable. Rule/trust evaluation
    /// is never frozen.
    frozen_skills: Arc<RwLock<Option<BTreeMap<String, SkillEntry>>>>,
    hitl_escalation: Option<Arc<dyn crate::m10_safety_guard::HitlApprover>>,
    disabled_skills_loader: Option<DisabledSkillsLoader>,
}

/// Static epoch-0 bundle of profile-level `force_enable` skills baked once before launching
/// stateless cold workers (e.g. `FrontierDriver` + `FrontierPump`) so workers inherit skill
/// playbooks, pinned `iron_rules`, `forbid_cmd_regex` guards, and recency imprints with zero
/// runtime prefix drift.
#[derive(Clone, Debug, Default)]
pub struct ForcedSkillsStaticBundle {
    pub prefix_block: String,
    pub iron_rules: Vec<String>,
    pub synthesizer_rules: Vec<String>,
    pub reasoning_prohibitions: Vec<String>,
    pub contracts: Vec<ActiveSkillContract>,
    pub imprints: Vec<CompiledImprintRule>,
    pub loaded_skills: Vec<String>,
}

impl ProgressiveSkillsPlugin {
    pub fn new(config: ProgressiveSkillsConfig) -> Self {
        let policy_options = M02PolicyOptions::default();
        let untrusted = policy_options.untrusted_repo;
        let quarantine = policy_options.quarantine_workspace_skills;
        let force_enable = policy_options.force_enable.clone();
        let imprint_only_skills = policy_options.imprint_only_skills.clone();
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "progressive_skills".to_owned(),
                version: "0.2.0".to_owned(),
                durability: Durability::Substrate,
                description: "3-stage SKILL.md YAML frontmatter index, on-demand body/appendix loader, multi-ecosystem rules & untrusted isolation.".to_owned(),
            },
            config,
            policy_options,
            untrusted_flag: AtomicBool::new(untrusted),
            live_quarantine_workspace_skills: AtomicBool::new(quarantine),
            live_force_enable: StdRwLock::new(force_enable),
            live_imprint_only_skills: StdRwLock::new(imprint_only_skills),
            policy_dirty: AtomicBool::new(false),
            catalog: Arc::new(RwLock::new(SkillCatalog::default())),
            runtime: Arc::new(RwLock::new(M02RuntimeState::default())),
            activations: Arc::new(SkillActivationLedger::default()),
            contracts: Arc::new(RwLock::new(SessionContractStore::default())),
            unlocked_tools_cache: StdRwLock::new(BTreeMap::new()),
            imprints: StdRwLock::new(BTreeMap::new()),
            frozen_skills: Arc::new(RwLock::new(None)),
            hitl_escalation: None,
            disabled_skills_loader: None,
        }
    }

    /// Registers a live loader returning disabled skill names/slugs for the current workspace
    /// so user enable/disable toggles take effect automatically on the next turn.
    pub fn with_disabled_skills_loader(mut self, loader: DisabledSkillsLoader) -> Self {
        self.disabled_skills_loader = Some(loader);
        self
    }

    /// Enables interactive HITL escalation instead of silently blocking when a skill's
    /// `forbidden_commands` contract matches a tool call.
    pub fn with_hitl_escalation(
        mut self,
        hitl: Arc<dyn crate::m10_safety_guard::HitlApprover>,
    ) -> Self {
        self.hitl_escalation = Some(hitl);
        self
    }

    /// Freezes the current Stage-1 skills index until the next session boundary.
    pub async fn freeze_index(&self) {
        let snapshot = self.catalog.read().await.skills.clone();
        *self.frozen_skills.write().await = Some(snapshot);
    }

    /// Lifts the index freeze (new plugin instances always start unfrozen).
    pub async fn unfreeze_index(&self) {
        *self.frozen_skills.write().await = None;
    }

    /// Helper constructing a session imprint slot honoring `policy_options.max_active_imprints_per_turn`.
    fn new_imprint_state(&self) -> SessionImprintState {
        SessionImprintState {
            coordinator: RecencyImprintCoordinator::new(
                Vec::new(),
                ImprintCoordinatorConfig {
                    max_active_per_turn: self.policy_options.max_active_imprints_per_turn,
                    ..ImprintCoordinatorConfig::default()
                },
            ),
            ..SessionImprintState::default()
        }
    }

    /// Marks `session_id` as resumed from persisted history so `session_resume` imprints
    /// activate cleanly on the first model turn after skill contracts sync.
    pub fn on_session_resume(&self, session_id: &SessionId) {
        if let Ok(mut map) = self.imprints.write() {
            let slot = map
                .entry(session_id.clone())
                .or_insert_with(|| self.new_imprint_state());
            if slot.coordinator.is_empty() {
                slot.pending_session_resume = true;
            } else {
                slot.pending_session_resume = false;
                slot.coordinator.on_session_resume();
            }
        }
    }

    pub async fn index_frozen(&self) -> bool {
        self.frozen_skills.read().await.is_some()
    }

    /// Registers the read-only builtin skill roots (e.g. the harness `skills/` directory).
    /// Skills under these roots are flagged `is_builtin` and become curator-exempt.
    pub fn set_builtin_skill_roots(&self, roots: Vec<PathBuf>) {
        self.activations.set_builtin_roots(roots);
        self.policy_dirty.store(true, Ordering::Release);
    }

    /// Shared per-session `skill_load` activation ledger.
    pub fn activations(&self) -> &Arc<SkillActivationLedger> {
        &self.activations
    }

    /// Protection facts for a catalogued skill (`None` when not indexed).
    pub async fn skill_protection(&self, name: &str) -> Option<SkillProtection> {
        let entry = self.catalog.read().await.skills.get(name).cloned()?;
        Some(SkillProtection {
            skill_name: entry.frontmatter.name.clone(),
            skill_md_path: entry.skill_md_path.clone(),
            skill_dir: entry.skill_dir.clone(),
            is_builtin: self.activations.is_builtin_path(&entry.skill_md_path),
            pinned: entry.frontmatter.pinned,
            content_sha256: fingerprint_skill_md(&entry.skill_md_path)?,
        })
    }

    pub fn with_policy_options(mut self, options: M02PolicyOptions) -> Self {
        self.untrusted_flag
            .store(options.untrusted_repo, Ordering::Relaxed);
        self.live_quarantine_workspace_skills
            .store(options.quarantine_workspace_skills, Ordering::Relaxed);
        if let Ok(mut g) = self.live_force_enable.write() {
            *g = options.force_enable.clone();
        }
        if let Ok(mut g) = self.live_imprint_only_skills.write() {
            *g = options.imprint_only_skills.clone();
        }
        self.policy_options = options;
        self
    }

    pub fn with_untrusted_repo(mut self, untrusted: bool) -> Self {
        self.policy_options.untrusted_repo = untrusted;
        self.untrusted_flag.store(untrusted, Ordering::Relaxed);
        self
    }

    pub fn set_untrusted_repo(&self, untrusted: bool) {
        if self.untrusted_flag.swap(untrusted, Ordering::Relaxed) != untrusted {
            self.policy_dirty.store(true, Ordering::Release);
        }
    }

    pub fn is_untrusted_repo(&self) -> bool {
        self.untrusted_flag.load(Ordering::Relaxed)
    }

    /// Synchronizes live scenario skill policy (forced skills, workspace quarantine, and
    /// untrusted-repo trust posture) on scenario hot-switches without rebuilding the plugin.
    pub fn sync_scenario_policy(
        &self,
        force_enable: Vec<String>,
        quarantine_workspace_skills: bool,
        untrusted_repo: bool,
    ) {
        let prev_quarantine = self
            .live_quarantine_workspace_skills
            .swap(quarantine_workspace_skills, Ordering::Relaxed);
        let prev_untrusted = self.untrusted_flag.swap(untrusted_repo, Ordering::Relaxed);
        let mut force_changed = false;
        if let Ok(mut g) = self.live_force_enable.write() {
            force_changed = *g != force_enable;
            *g = force_enable;
        }
        if prev_quarantine != quarantine_workspace_skills
            || prev_untrusted != untrusted_repo
            || force_changed
        {
            self.policy_dirty.store(true, Ordering::Release);
        }
    }

    /// Returns the union of `unlock_tools` from active forced-skill contracts for `session_id`.
    pub fn active_unlocked_tools(&self, session_id: &SessionId) -> BTreeSet<String> {
        self.unlocked_tools_cache
            .read()
            .ok()
            .and_then(|g| g.get(session_id).cloned())
            .unwrap_or_default()
    }

    pub fn with_ecosystem_rule_budget(mut self, max_bytes: usize) -> Self {
        self.policy_options.ecosystem_rule_budget_bytes = max_bytes;
        self
    }

    pub fn with_interactive_terminal_rule(mut self, enabled: bool) -> Self {
        self.policy_options.inject_interactive_terminal_rule = enabled;
        self
    }

    pub fn with_force_enable(mut self, skills: Vec<String>) -> Self {
        if let Ok(mut g) = self.live_force_enable.write() {
            *g = skills.clone();
        }
        self.policy_options.force_enable = skills;
        self
    }

    pub fn with_imprint_only_skills(mut self, skills: Vec<String>) -> Self {
        if let Ok(mut g) = self.live_imprint_only_skills.write() {
            *g = skills.clone();
        }
        self.policy_options.imprint_only_skills = skills;
        self
    }

    pub fn with_quarantine_workspace_skills(mut self, enabled: bool) -> Self {
        self.live_quarantine_workspace_skills
            .store(enabled, Ordering::Relaxed);
        self.policy_options.quarantine_workspace_skills = enabled;
        self
    }

    pub async fn active_contracts(&self, session_id: &SessionId) -> Vec<ActiveSkillContract> {
        self.contracts.read().await.active_for_session(session_id)
    }

    pub fn config(&self) -> &ProgressiveSkillsConfig {
        &self.config
    }

    pub fn policy_options(&self) -> &M02PolicyOptions {
        &self.policy_options
    }

    /// Deterministically discovers and renders profile-level `force_enable` skills into an
    /// immutable epoch-0 static prefix block + pinned `iron_rules` + compiled `forbid_cmd_regex`
    /// contracts without mutating runtime messages or provider KV-cache prefixes.
    pub fn render_forced_skills_static_bundle(
        &self,
        workspace_root: &Path,
        work_dir: &Path,
    ) -> ForcedSkillsStaticBundle {
        let force_names = self
            .live_force_enable
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.policy_options.force_enable.clone());
        let imprint_only_names = self
            .live_imprint_only_skills
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.policy_options.imprint_only_skills.clone());
        self.render_skills_static_bundle_with_imprints(
            &force_names,
            &imprint_only_names,
            workspace_root,
            work_dir,
        )
    }

    /// Renders an explicit list of skill names into an epoch-0 static prefix bundle +
    /// compiled command contracts without mutating the plugin's own `force_enable` list.
    pub fn render_skills_static_bundle(
        &self,
        force_names: &[String],
        workspace_root: &Path,
        work_dir: &Path,
    ) -> ForcedSkillsStaticBundle {
        self.render_skills_static_bundle_with_imprints(force_names, &[], workspace_root, work_dir)
    }

    /// Renders explicit `force_names` (full static prefix + contracts + imprints) alongside
    /// `imprint_only_names` (zero static prefix / iron-rule / command-guard injection; compiles
    /// and mounts only their passive recency imprints).
    pub fn render_skills_static_bundle_with_imprints(
        &self,
        force_names: &[String],
        imprint_only_names: &[String],
        workspace_root: &Path,
        work_dir: &Path,
    ) -> ForcedSkillsStaticBundle {
        if force_names.is_empty() && imprint_only_names.is_empty() {
            return ForcedSkillsStaticBundle::default();
        }
        let untrusted = self.is_untrusted_repo();
        let quarantine = self.live_quarantine_workspace_skills.load(Ordering::Relaxed);
        let builtin_roots = self.activations.builtin_roots();
        let catalog = rules::discover_skills_with_options(
            workspace_root,
            work_dir,
            &self.config,
            untrusted,
            quarantine,
            &builtin_roots,
        );
        // Populate `self.catalog` eagerly so `SkillLoadTool` works immediately inside
        // Frontier workers even when `m02_progressive_skills` is excluded from worker
        // `PluginManager`s to preserve `PrefixStabilityGuard` epoch 0.
        if let Ok(mut guard) = self.catalog.try_write()
            && guard.skills.is_empty()
        {
            *guard = catalog.clone();
        }
        let mut blocks = Vec::new();
        let mut iron_rules = Vec::new();
        let mut seen_rules = BTreeSet::new();
        let mut synthesizer_rules = Vec::new();
        let mut seen_synth_rules = BTreeSet::new();
        let mut reasoning_prohibitions = Vec::new();
        let mut seen_prohibitions = BTreeSet::new();
        let mut contracts = Vec::new();
        let mut imprints = Vec::new();
        let mut seen_imprint_ids = BTreeSet::new();
        let mut loaded_skills = Vec::new();
        let mut seen_names = BTreeSet::new();
        for requested in force_names {
            let req = requested.trim();
            if req.is_empty() {
                continue;
            }
            let Some(entry) = catalog.skills.get(req).or_else(|| {
                catalog
                    .skills
                    .values()
                    .find(|s| s.frontmatter.name.eq_ignore_ascii_case(req))
            }) else {
                continue;
            };
            if !seen_names.insert(entry.frontmatter.name.clone()) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&entry.skill_md_path) else {
                continue;
            };
            let Ok((_fm, body)) = parse_skill_md(&raw) else {
                continue;
            };
            let contract = compile_skill_contract_with_mode(
                entry,
                &raw,
                &body,
                self.policy_options.imprint_mode,
            );
            if self.policy_options.inject_forced_skill_body {
                blocks.push(format!(
                    "<forced_skill name=\"{}\" sha256=\"{}\">\n{}\n</forced_skill>",
                    contract.name,
                    contract.sha256,
                    body.trim()
                ));
            } else {
                blocks.push(render_forced_skill_index_block(entry, &contract));
            }
            for rule in &contract.iron_rules {
                let pinned = format!("[PINNED][skill:{}] {rule}", contract.name);
                if seen_rules.insert(pinned.clone()) {
                    iron_rules.push(pinned);
                }
            }
            for srule in &contract.synthesizer_rules {
                if seen_synth_rules.insert(srule.clone()) {
                    synthesizer_rules.push(srule.clone());
                }
            }
            for prohib in &contract.reasoning_prohibitions {
                if seen_prohibitions.insert(prohib.clone()) {
                    reasoning_prohibitions.push(prohib.clone());
                }
            }
            for rule in &contract.imprints {
                if seen_imprint_ids.insert(rule.spec.id.clone()) {
                    imprints.push(rule.clone());
                }
            }
            loaded_skills.push(contract.name.clone());
            contracts.push(contract);
        }
        for requested in imprint_only_names {
            let req = requested.trim();
            if req.is_empty() {
                continue;
            }
            let Some(entry) = catalog.skills.get(req).or_else(|| {
                catalog
                    .skills
                    .values()
                    .find(|s| s.frontmatter.name.eq_ignore_ascii_case(req))
            }) else {
                continue;
            };
            if !seen_names.insert(entry.frontmatter.name.clone()) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&entry.skill_md_path) else {
                continue;
            };
            let Ok((_fm, body)) = parse_skill_md(&raw) else {
                continue;
            };
            let contract = compile_skill_contract_with_mode(
                entry,
                &raw,
                &body,
                self.policy_options.imprint_mode,
            );
            let mut added_imprints = Vec::new();
            for rule in contract.imprints {
                if seen_imprint_ids.insert(rule.spec.id.clone()) {
                    imprints.push(rule.clone());
                    added_imprints.push(rule);
                }
            }
            if !added_imprints.is_empty() {
                contracts.push(ActiveSkillContract {
                    name: contract.name,
                    sha256: contract.sha256,
                    unlock_tools: Vec::new(),
                    forbid_cmd_patterns: Vec::new(),
                    forbid_cmd_hint: None,
                    on_stop_check: Vec::new(),
                    iron_rules: Vec::new(),
                    synthesizer_rules: Vec::new(),
                    reasoning_prohibitions: Vec::new(),
                    imprints: added_imprints,
                });
            }
        }
        ForcedSkillsStaticBundle {
            prefix_block: blocks.join("\n\n"),
            iron_rules,
            synthesizer_rules,
            reasoning_prohibitions,
            contracts,
            imprints,
            loaded_skills,
        }
    }

    pub async fn refresh_index(&self, workspace_root: &Path, work_dir: &Path) {
        let untrusted = self.is_untrusted_repo();
        self.refresh_index_with_trust(workspace_root, work_dir, untrusted)
            .await;
    }

    async fn refresh_index_with_trust(
        &self,
        workspace_root: &Path,
        work_dir: &Path,
        effective_untrusted: bool,
    ) {
        let builtin_roots = self.activations.builtin_roots();
        let quarantine = self.live_quarantine_workspace_skills.load(Ordering::Relaxed);
        let mut effective_cfg = self.config.clone();
        for builtin in &builtin_roots {
            if !effective_cfg.skill_roots.contains(builtin) {
                effective_cfg.skill_roots.push(builtin.clone());
            }
        }
        let mut discovered = rules::discover_skills_with_options(
            workspace_root,
            work_dir,
            &effective_cfg,
            effective_untrusted,
            quarantine,
            &builtin_roots,
        );
        if let Some(loader) = &self.disabled_skills_loader {
            let disabled = loader(workspace_root);
            if !disabled.is_empty() {
                discovered.skills.retain(|name, entry| {
                    let slug = entry
                        .skill_dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    !disabled.contains(name) && !disabled.contains(&slug)
                });
            }
        }
        if let Some(frozen) = self.frozen_skills.read().await.as_ref() {
            discovered.skills = frozen.clone();
        }
        {
            let mut guard = self.catalog.write().await;
            *guard = discovered;
        }
        let bundle = if !effective_untrusted && self.policy_options.load_ecosystem_rules {
            rules::load_ecosystem_rules_bundle(
                workspace_root,
                work_dir,
                &self.config,
                self.policy_options.ecosystem_rule_budget_bytes,
            )
        } else {
            None
        };
        let dynamic_rules = if !effective_untrusted && self.policy_options.load_dynamic_glob_rules {
            rules::load_workspace_dynamic_rules(workspace_root, work_dir)
        } else {
            Vec::new()
        };
        let mut rt = self.runtime.write().await;
        rt.effective_untrusted = effective_untrusted;
        rt.ecosystem_rules_bundle = bundle;
        rt.dynamic_rules = dynamic_rules;
    }

    pub async fn catalog_snapshot(&self) -> SkillCatalog {
        self.catalog.read().await.clone()
    }

    pub async fn load_mcp_config(&self, workspace_root: &Path) -> PluginResult<Option<Value>> {
        let rt = self.runtime.read().await;
        let untrusted = self.is_untrusted_repo() || rt.effective_untrusted;
        if !self.policy_options.enforce_trusted_mcp_gate && !untrusted {
            let mcp_path = workspace_root.join(".mcp.json");
            if !mcp_path.is_file() {
                return Ok(None);
            }
            let raw = std::fs::read_to_string(&mcp_path)?;
            return Ok(Some(serde_json::from_str(&raw)?));
        }
        load_trusted_mcp_config(workspace_root, untrusted)
    }

    fn resolve_effective_untrusted(&self, ctx: &PluginContext, start: &AgentStartContext) -> bool {
        if self.is_untrusted_repo() {
            return true;
        }
        if metadata_bool(&ctx.metadata, "untrusted_repo") == Some(true)
            || metadata_bool(&start.metadata, "untrusted_repo") == Some(true)
        {
            return true;
        }
        let scenario = metadata_str(&start.metadata, "scenario")
            .or_else(|| metadata_str(&start.metadata, "scenario_id"))
            .or_else(|| metadata_str(&ctx.metadata, "scenario"))
            .or_else(|| metadata_str(&ctx.metadata, "scenario_id"));
        if let Some(s) = scenario {
            let norm = s.trim().to_ascii_lowercase();
            return self
                .policy_options
                .untrusted_scenarios
                .iter()
                .any(|u| u.trim().eq_ignore_ascii_case(&norm));
        }
        false
    }
}

fn metadata_bool(map: &BTreeMap<String, Value>, key: &str) -> Option<bool> {
    map.get(key).and_then(Value::as_bool)
}

fn metadata_str<'a>(map: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

impl Default for ProgressiveSkillsPlugin {
    fn default() -> Self {
        Self::new(ProgressiveSkillsConfig::default())
    }
}

#[async_trait]
impl HarnessPlugin for ProgressiveSkillsPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(SkillLoadTool {
            catalog: Arc::clone(&self.catalog),
            activations: Arc::clone(&self.activations),
        })]
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        let untrusted = self.resolve_effective_untrusted(ctx, start);
        self.policy_dirty.store(false, Ordering::Release);
        self.refresh_index_with_trust(&ctx.workspace_root, &start.work_dir, untrusted)
            .await;

        if self.policy_options.inject_interactive_terminal_rule
            && !start
                .static_system_prefix
                .contains(INTERACTIVE_TERMINAL_RULE)
        {
            if !start.static_system_prefix.trim().is_empty() {
                start.static_system_prefix.push_str("\n\n");
            }
            start
                .static_system_prefix
                .push_str(INTERACTIVE_TERMINAL_RULE);
        }

        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        // Detect compaction and extract genuine user context on raw incoming messages before
        // M02 inserts Stage-1 index or forced-skill blocks (preventing SKILL.md self-matching).
        let user_context_text = extract_user_context_text(model_ctx.messages);
        let compaction_detected = self
            .imprints
            .write()
            .map(|mut map| {
                map.entry(ctx.session_id.clone())
                    .or_insert_with(|| self.new_imprint_state())
                    .compaction
                    .observe(model_ctx.messages)
            })
            .unwrap_or(false);

        if self.policy_dirty.swap(false, Ordering::AcqRel) {
            let untrusted = self.is_untrusted_repo();
            self.refresh_index_with_trust(&ctx.workspace_root, &ctx.work_dir, untrusted)
                .await;
        }
        let guard = self.catalog.read().await;
        let rt = self.runtime.read().await;

        let mut sections = Vec::new();
        if !rt.effective_untrusted {
            if let Some(bundle) = &rt.ecosystem_rules_bundle {
                sections.push(bundle.clone());
            } else if !self.policy_options.load_ecosystem_rules
                && let Some((path, map_text)) = &guard.agents_map
            {
                sections.push(format!(
                    "[AGENTS.md Map ({})]\n{}",
                    path.display(),
                    map_text
                ));
            }
        }

        if !guard.skills.is_empty() {
            let mut lines = vec![
                "[Available Skills (Stage 1 Index — call 'skill_load' for full instructions)]"
                    .to_owned(),
            ];
            for entry in guard.skills.values() {
                let fm = &entry.frontmatter;
                let tags = if fm.tags.is_empty() {
                    String::new()
                } else {
                    format!(" [tags: {}]", fm.tags.join(", "))
                };
                lines.push(format!("- {}: {}{}", fm.name, fm.description, tags));
            }
            sections.push(lines.join("\n"));
        }

        if !sections.is_empty() {
            model_ctx
                .messages
                .insert(0, ChatMessage::system(sections.join("\n\n")));
        }

        let live_force_enable = self
            .live_force_enable
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.policy_options.force_enable.clone());
        let mut contracts_guard = self.contracts.write().await;
        contracts_guard.retain_catalogued(&ctx.session_id, &guard);
        enforcer::enforce_skills_before_model(
            ctx,
            &guard,
            &self.activations,
            &mut contracts_guard,
            &live_force_enable,
            self.policy_options.imprint_mode,
            self.policy_options.inject_forced_skill_body,
            model_ctx.messages,
            model_ctx.visible_tool_mask,
        )
        .await?;
        let active_session_contracts = contracts_guard.active_for_session(&ctx.session_id);
        let unlocked_union: BTreeSet<String> = active_session_contracts
            .iter()
            .flat_map(|c| c.unlock_tools.iter().cloned())
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        if let Ok(mut cache) = self.unlocked_tools_cache.write() {
            if unlocked_union.is_empty() {
                cache.remove(&ctx.session_id);
            } else {
                cache.insert(ctx.session_id.clone(), unlocked_union);
            }
        }
        let mut seen_imprint_ids = BTreeSet::new();
        let mut compiled_imprints: Vec<CompiledImprintRule> = Vec::new();
        for c in &active_session_contracts {
            for rule in &c.imprints {
                if seen_imprint_ids.insert(rule.spec.id.clone()) {
                    compiled_imprints.push(rule.clone());
                }
            }
        }
        let live_imprint_only = self
            .live_imprint_only_skills
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.policy_options.imprint_only_skills.clone());
        if !live_imprint_only.is_empty() {
            let active_names: BTreeSet<&str> = active_session_contracts
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            for requested in &live_imprint_only {
                let req = requested.trim();
                if req.is_empty() {
                    continue;
                }
                let Some(entry) = guard.skills.get(req).or_else(|| {
                    guard
                        .skills
                        .values()
                        .find(|s| s.frontmatter.name.eq_ignore_ascii_case(req))
                }) else {
                    continue;
                };
                if active_names.contains(entry.frontmatter.name.as_str()) {
                    continue;
                }
                let Ok(raw) = std::fs::read_to_string(&entry.skill_md_path) else {
                    continue;
                };
                let Ok((_fm, body)) = parse_skill_md(&raw) else {
                    continue;
                };
                let contract = compile_skill_contract_with_mode(
                    entry,
                    &raw,
                    &body,
                    self.policy_options.imprint_mode,
                );
                for rule in contract.imprints {
                    if seen_imprint_ids.insert(rule.spec.id.clone()) {
                        compiled_imprints.push(rule);
                    }
                }
            }
        }
        drop(contracts_guard);

        let visible_tools =
            effective_visible_tool_names(model_ctx.tools, model_ctx.visible_tool_mask.as_ref());
        let is_wrapup = model_ctx
            .messages
            .last()
            .is_some_and(|m| m.content.contains("[FINAL WRAP-UP STEP]"));
        if let Ok(mut map) = self.imprints.write() {
            let slot = map
                .entry(ctx.session_id.clone())
                .or_insert_with(|| self.new_imprint_state());
            slot.last_observed_step = Some(model_ctx.step);
            slot.coordinator.sync_rules(compiled_imprints);
            if !slot.coordinator.is_empty() {
                if !slot.cold_start_fired {
                    slot.coordinator.observe_context(&user_context_text);
                    slot.cold_start_fired = true;
                    slot.coordinator.on_worker_cold_start();
                } else if !user_context_text.is_empty() {
                    slot.coordinator.observe_context(&user_context_text);
                }
                if slot.pending_session_resume {
                    slot.pending_session_resume = false;
                    slot.coordinator.on_session_resume();
                }
            }
            if compaction_detected {
                slot.coordinator.on_post_compaction();
            }
            let rendered = slot
                .coordinator
                .render_for_turn(is_wrapup, visible_tools.as_ref());
            append_persistent_plugin_tail(model_ctx.messages, "m02_imprints", &rendered);
        }

        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        mut call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let active_contracts = self.contracts.read().await.active_for_session(&ctx.session_id);
        if !active_contracts.is_empty() {
            if let Some((skill_name, blocked_msg)) =
                check_forbidden_command_with_skill(&active_contracts, &call)
            {
                let approved = if let Some(hitl) = &self.hitl_escalation {
                    let resp = hitl
                        .request_approval(crate::m10_safety_guard::ApprovalRequest {
                            session_id: ctx.session_id.clone(),
                            agent_id: ctx.agent_id.clone(),
                            tool_name: call.name.clone(),
                            arguments: call.arguments.clone(),
                            reason: format!(
                                "High-risk action: skill '{skill_name}' guard flagged '{}' ({blocked_msg}). Allow once?",
                                call.name
                            ),
                        })
                        .await?;
                    resp.approved
                } else {
                    false
                };
                if !approved {
                    if let Ok(mut map) = self.imprints.write() {
                        map.entry(ctx.session_id.clone())
                            .or_insert_with(|| self.new_imprint_state())
                            .coordinator
                            .on_contract_rejected(&skill_name, &call.name, &blocked_msg);
                    }
                    return Ok(ToolOutput::err(blocked_msg));
                }
            }
            propagate_iron_rules_to_subagent(&active_contracts, &mut call);
        }

        let tool_name = call.name.clone();
        let args = call.arguments.clone();
        let mut output = next.call(call).await?;
        if let Ok(mut map) = self.imprints.write()
            && let Some(slot) = map.get_mut(&ctx.session_id)
            && !slot.coordinator.is_empty()
        {
            slot.coordinator.on_tool_executed(ImprintToolOutcome {
                tool_name: &tool_name,
                arguments: &args,
                output_content: &output.content,
                output_metadata: &output.metadata,
                offloaded_path: output.offloaded_path.as_deref(),
                is_error: output.is_error,
                ledger_delta: false,
            });
            let step = slot.last_observed_step.unwrap_or_else(|| {
                let s = slot.fallback_step;
                slot.fallback_step = slot.fallback_step.saturating_add(1);
                s
            });
            let (loop_stall_steps, zero_variance_streak) = slot.activity.observe_tool(
                step,
                &tool_name,
                &args,
                &output.content,
                &output.metadata,
                output.is_error,
                false,
            );
            if loop_stall_steps > 0 {
                slot.coordinator.on_stall_warning(loop_stall_steps);
            }
            if zero_variance_streak > 0 {
                slot.coordinator
                    .on_zero_variance_streak(zero_variance_streak);
            }
        }
        if output.is_error || !rules::is_rule_target_tool(&tool_name) {
            return Ok(output);
        }

        let rt = self.runtime.read().await;
        if rt.effective_untrusted
            || !self.policy_options.load_dynamic_glob_rules
            || rt.dynamic_rules.is_empty()
        {
            return Ok(output);
        }

        rules::attach_matching_rules(
            &rt.dynamic_rules,
            &ctx.workspace_root,
            &tool_ctx.work_dir,
            &tool_name,
            &args,
            &mut output,
        );
        Ok(output)
    }

    async fn on_stop(
        &self,
        ctx: &PluginContext,
        _stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        let active_contracts = self.contracts.read().await.active_for_session(&ctx.session_id);
        let requires_frontier_check = active_contracts.iter().any(|c| {
            c.on_stop_check
                .iter()
                .any(|chk| chk.eq_ignore_ascii_case("frontier_completeness"))
        });
        if requires_frontier_check
            && !crate::m07_deterministic_verifier::frontier_gate::is_session_budget_exhausted(ctx)
                .await
        {
            let remaining =
                crate::m14_frontier_ledger::matrix::FrontierMatrix::high_priority_remaining(
                    ctx.blackboard.as_ref(),
                )
                .await?;
            if !remaining.is_empty() {
                return Ok(HookDecision::Retry {
                    feedback: format!(
                        "[M02 Skill Contract on_stop] Active forced skill requires frontier completeness; {} high-priority cell(s) remain uncovered.",
                        remaining.len()
                    ),
                });
            }
        }
        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.contracts.write().await.clear_session(&ctx.session_id);
        if let Ok(mut cache) = self.unlocked_tools_cache.write() {
            cache.remove(&ctx.session_id);
        }
        if let Ok(mut map) = self.imprints.write() {
            map.remove(&ctx.session_id);
        }
        Ok(())
    }
}
