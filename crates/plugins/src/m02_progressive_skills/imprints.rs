//! Domain-agnostic recency imprint specification, compilation, and session coordinator.
//!
//! Guarantees:
//! - **100% Domain-Agnostic**: Zero domain keywords, zero hardcoded external CLI tool names,
//!   and zero file extension whitelists in Rust. All regexes, command skeletons, and tool
//!   patterns are declared declaratively in `SKILL.md` YAML frontmatter.
//! - **Zero KV-Cache Prefix Drift (`PrefixStabilityGuard` epoch 0)**: Never mutates
//!   `static_system_prefix` or `tools`. Active imprints render strictly as an ephemeral
//!   coalesced tail merged into the trailing `Role::User` message via [`append_ephemeral_tail`].
//! - **Relaxed Practical Defaults**: Unlimited session fires (`max_fires_per_session: None`),
//!   unlimited simultaneous active signals (`max_active_per_turn: None`, deduplicated by `id`),
//!   verbatim non-truncated `body`, configurable `8KB + 8KB` output scan window, and dual early
//!   cancellation (`cancel_on_tools` + `cancel_on_args_regex`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use qioqio_core::{ChatMessage, Role, ToolSpec, fnv1a_hex};
use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_DECAY_TURNS: u32 = 2;
pub const DEFAULT_COOLDOWN_TURNS: u32 = 4;
pub const DEFAULT_OUTPUT_SCAN_HEAD_BYTES: usize = 8_192;
pub const DEFAULT_OUTPUT_SCAN_TAIL_BYTES: usize = 8_192;
pub const DEFAULT_MIN_CONSECUTIVE_ERRORS: usize = 1;
pub const DEFAULT_MIN_FALLBACK_STREAK: usize = 3;
pub const DEFAULT_MIN_STALL_STEPS: usize = 2;

fn default_decay_turns() -> u32 {
    DEFAULT_DECAY_TURNS
}

fn default_cooldown_turns() -> u32 {
    DEFAULT_COOLDOWN_TURNS
}

fn default_output_scan_head_bytes() -> usize {
    DEFAULT_OUTPUT_SCAN_HEAD_BYTES
}

fn default_output_scan_tail_bytes() -> usize {
    DEFAULT_OUTPUT_SCAN_TAIL_BYTES
}

fn default_min_consecutive_errors() -> usize {
    DEFAULT_MIN_CONSECUTIVE_ERRORS
}

fn default_min_fallback_streak() -> usize {
    DEFAULT_MIN_FALLBACK_STREAK
}

fn default_min_stall_steps() -> usize {
    DEFAULT_MIN_STALL_STEPS
}

/// Priority ordering for active recency imprints (`Critical > High > Normal`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ImprintPriority {
    #[default]
    Normal,
    High,
    Critical,
}

impl ImprintPriority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

/// Runtime event trigger declared in `SKILL.md` frontmatter under `imprints:`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImprintTriggerSpec {
    /// Triggered whenever a skill contract rejects a tool invocation (e.g. `forbid_cmd_regex`).
    ContractRejected,
    /// Triggered after `min_consecutive` consecutive error outcomes on matching tools.
    ToolError {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_names: Vec<String>,
        #[serde(default = "default_min_consecutive_errors")]
        min_consecutive: usize,
    },
    /// Triggered when a matching tool times out or unexpectedly auto-detaches.
    ToolTimeoutOrDetached {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_names: Vec<String>,
    },
    /// Triggered when tool output is physically spilled or truncated (matches generic M13/M05
    /// spill tags such as `binary`, `minified`, `truncated`, `offloaded`, `spilled`).
    OutputSpill {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        spill_tags: Vec<String>,
    },
    /// Triggered when a matching tool's output head+tail scan matches `regex`.
    ToolOutputRegex {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_names: Vec<String>,
        regex: String,
    },
    /// Triggered after `min_streak` consecutive calls to matching tools with no ledger delta.
    FallbackToolStreak {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_names: Vec<String>,
        #[serde(default = "default_min_fallback_streak")]
        min_streak: usize,
    },
    /// Triggered when step-activity stall count reaches `min_stall_steps`.
    StallWarning {
        #[serde(default = "default_min_stall_steps")]
        min_stall_steps: usize,
    },
    /// Triggered when a cold worker enters `SlotGear::Focus`.
    GearFocusEnter,
    /// Triggered after context compaction compacts conversation history.
    PostCompaction,
    /// Triggered once when a cold worker begins its slice.
    WorkerColdStart,
}

/// Declarative YAML-serializable recency imprint card authored in `SKILL.md`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillImprintSpec {
    pub id: String,
    #[serde(default)]
    pub priority: ImprintPriority,
    pub trigger: ImprintTriggerSpec,
    /// Verbatim imprint body (never artificially truncated in Rust).
    pub body: String,
    #[serde(default = "default_decay_turns")]
    pub decay_turns: u32,
    #[serde(default = "default_cooldown_turns")]
    pub cooldown_turns: u32,
    /// Unlimited (`None`) by default so long multi-stage sessions are never permanently blinded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fires_per_session: Option<u32>,
    /// Defaults to `false` for `Critical` and `true` for `Normal`/`High`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppress_during_wrapup: Option<bool>,
    /// Opt-in suppression when a tool produces an objective ledger delta (`false` by default).
    #[serde(default)]
    pub suppress_on_ledger_delta: bool,
    /// Native harness tool names whose invocation immediately cancels this active imprint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancel_on_tools: Vec<String>,
    /// Optional regex against tool arguments/command that immediately cancels this active imprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_on_args_regex: Option<String>,
    /// Optional list of tools that must all be visible before this imprint activates/renders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_tools_unlocked: Vec<String>,
}

impl SkillImprintSpec {
    /// Effective wrap-up suppression: `Critical` defaults to `false`, `Normal`/`High` to `true`.
    pub fn effective_suppress_during_wrapup(&self) -> bool {
        self.suppress_during_wrapup
            .unwrap_or(!matches!(self.priority, ImprintPriority::Critical))
    }

    pub fn effective_decay_turns(&self) -> u32 {
        self.decay_turns.max(1)
    }
}

/// Coordinator-wide runtime tuning parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImprintCoordinatorConfig {
    /// Optional cap on simultaneous rendered imprints per turn (`None` = unlimited by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_per_turn: Option<usize>,
    #[serde(default = "default_output_scan_head_bytes")]
    pub output_scan_head_bytes: usize,
    #[serde(default = "default_output_scan_tail_bytes")]
    pub output_scan_tail_bytes: usize,
}

impl Default for ImprintCoordinatorConfig {
    fn default() -> Self {
        Self {
            max_active_per_turn: None,
            output_scan_head_bytes: DEFAULT_OUTPUT_SCAN_HEAD_BYTES,
            output_scan_tail_bytes: DEFAULT_OUTPUT_SCAN_TAIL_BYTES,
        }
    }
}

/// Compiled imprint rule bound to its owning skill with precompiled optional cancel regex.
#[derive(Clone, Debug)]
pub struct CompiledImprintRule {
    pub skill_name: String,
    pub spec: SkillImprintSpec,
    pub cancel_on_args_re: Option<Regex>,
}

/// Compiles declarative `SkillImprintSpec` entries from a `SKILL.md`, skipping malformed entries
/// with a warning rather than aborting skill loading.
pub fn compile_skill_imprints(
    skill_name: &str,
    specs: &[SkillImprintSpec],
) -> Vec<CompiledImprintRule> {
    let mut out = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for raw in specs {
        let id = raw.id.trim().to_owned();
        let body = raw.body.trim().to_owned();
        if id.is_empty() || body.is_empty() {
            tracing::warn!(skill = %skill_name, id = %raw.id, "ignoring imprint with empty id or body");
            continue;
        }
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        if let ImprintTriggerSpec::ToolOutputRegex { regex, .. } = &raw.trigger
            && let Err(err) = Regex::new(regex)
        {
            tracing::warn!(
                skill = %skill_name,
                id = %id,
                pattern = %regex,
                error = %err,
                "ignoring imprint with invalid ToolOutputRegex"
            );
            continue;
        }
        let cancel_on_args_re = match raw
            .cancel_on_args_regex
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(pat) => match Regex::new(pat) {
                Ok(re) => Some(re),
                Err(err) => {
                    tracing::warn!(
                        skill = %skill_name,
                        id = %id,
                        pattern = %pat,
                        error = %err,
                        "ignoring invalid cancel_on_args_regex on imprint"
                    );
                    None
                }
            },
            None => None,
        };
        let mut normalized = raw.clone();
        normalized.id = id;
        normalized.body = body;
        normalized.decay_turns = normalized.decay_turns.max(1);
        out.push(CompiledImprintRule {
            skill_name: skill_name.to_owned(),
            spec: normalized,
            cancel_on_args_re,
        });
    }
    out
}

/// Pure observable tool outcome fed into [`RecencyImprintCoordinator::on_tool_executed`].
#[derive(Clone, Copy, Debug)]
pub struct ImprintToolOutcome<'a> {
    pub tool_name: &'a str,
    pub arguments: &'a Value,
    pub output_content: &'a str,
    pub output_metadata: &'a BTreeMap<String, Value>,
    pub offloaded_path: Option<&'a Path>,
    pub is_error: bool,
    pub ledger_delta: bool,
}

#[derive(Clone, Debug, Default)]
struct RuleRuntimeState {
    remaining_turns: u32,
    cooldown_left: u32,
    fire_count: u32,
    consecutive_counter: usize,
    last_trigger_detail: Option<String>,
}

/// Read-only snapshot of a rule's runtime state for diagnostics and tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImprintRuleStateSnapshot {
    pub id: String,
    pub remaining_turns: u32,
    pub cooldown_left: u32,
    pub fire_count: u32,
}

/// Per-session / per-worker coordinator tracking active decaying recency imprints.
#[derive(Debug)]
pub struct RecencyImprintCoordinator {
    config: ImprintCoordinatorConfig,
    rules: Vec<CompiledImprintRule>,
    states: Vec<RuleRuntimeState>,
    output_regex_set: Option<RegexSet>,
    output_regex_rule_indices: Vec<usize>,
    rules_fingerprint: String,
}

impl Default for RecencyImprintCoordinator {
    fn default() -> Self {
        Self::new(Vec::new(), ImprintCoordinatorConfig::default())
    }
}

impl RecencyImprintCoordinator {
    pub fn new(rules: Vec<CompiledImprintRule>, config: ImprintCoordinatorConfig) -> Self {
        let mut coord = Self {
            config,
            rules: Vec::new(),
            states: Vec::new(),
            output_regex_set: None,
            output_regex_rule_indices: Vec::new(),
            rules_fingerprint: String::new(),
        };
        coord.sync_rules(rules);
        coord
    }

    pub fn config(&self) -> &ImprintCoordinatorConfig {
        &self.config
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    pub fn rule_states(&self) -> Vec<ImprintRuleStateSnapshot> {
        self.rules
            .iter()
            .zip(self.states.iter())
            .map(|(r, st)| ImprintRuleStateSnapshot {
                id: r.spec.id.clone(),
                remaining_turns: st.remaining_turns,
                cooldown_left: st.cooldown_left,
                fire_count: st.fire_count,
            })
            .collect()
    }

    /// Synchronizes active compiled rules while preserving runtime decay/cooldown/fire state
    /// for rule IDs that remain active and deduplicating by `spec.id`.
    pub fn sync_rules(&mut self, incoming: Vec<CompiledImprintRule>) {
        let mut deduped = Vec::new();
        let mut seen = BTreeSet::new();
        for rule in incoming {
            if seen.insert(rule.spec.id.clone()) {
                deduped.push(rule);
            }
        }
        let fp = compute_rules_fingerprint(&deduped);
        if fp == self.rules_fingerprint && deduped.len() == self.rules.len() {
            return;
        }

        let mut prev_states: BTreeMap<String, RuleRuntimeState> = self
            .rules
            .drain(..)
            .zip(self.states.drain(..))
            .map(|(r, st)| (r.spec.id, st))
            .collect();

        let mut patterns = Vec::new();
        let mut pattern_rule_indices = Vec::new();
        let mut next_states = Vec::with_capacity(deduped.len());

        for (idx, rule) in deduped.iter().enumerate() {
            let st = prev_states.remove(&rule.spec.id).unwrap_or_default();
            next_states.push(st);
            if let ImprintTriggerSpec::ToolOutputRegex { regex, .. } = &rule.spec.trigger {
                patterns.push(regex.clone());
                pattern_rule_indices.push(idx);
            }
        }

        let regex_set = if patterns.is_empty() {
            None
        } else {
            match RegexSet::new(&patterns) {
                Ok(set) => Some(set),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to compile ToolOutputRegex RegexSet");
                    None
                }
            }
        };

        self.rules = deduped;
        self.states = next_states;
        self.output_regex_set = regex_set;
        self.output_regex_rule_indices = pattern_rule_indices;
        self.rules_fingerprint = fp;
    }

    pub fn on_contract_rejected(&mut self, skill_name: &str, tool_name: &str, detail: &str) {
        for idx in 0..self.rules.len() {
            if matches!(self.rules[idx].spec.trigger, ImprintTriggerSpec::ContractRejected) {
                self.activate_rule(
                    idx,
                    Some(format!("contract_rejected:{skill_name}:{tool_name}:{detail}")),
                );
            }
        }
    }

    pub fn on_post_compaction(&mut self) {
        for idx in 0..self.rules.len() {
            if matches!(self.rules[idx].spec.trigger, ImprintTriggerSpec::PostCompaction) {
                self.activate_rule(idx, Some("post_compaction".to_owned()));
            }
        }
    }

    pub fn on_worker_cold_start(&mut self) {
        for idx in 0..self.rules.len() {
            if matches!(self.rules[idx].spec.trigger, ImprintTriggerSpec::WorkerColdStart) {
                self.activate_rule(idx, Some("worker_cold_start".to_owned()));
            }
        }
    }

    pub fn on_gear_focus_enter(&mut self) {
        for idx in 0..self.rules.len() {
            if matches!(self.rules[idx].spec.trigger, ImprintTriggerSpec::GearFocusEnter) {
                self.activate_rule(idx, Some("gear_focus_enter".to_owned()));
            }
        }
    }

    pub fn on_stall_warning(&mut self, loop_stall_steps: usize) {
        if loop_stall_steps == 0 {
            return;
        }
        for idx in 0..self.rules.len() {
            if let ImprintTriggerSpec::StallWarning { min_stall_steps } =
                &self.rules[idx].spec.trigger
                && loop_stall_steps >= (*min_stall_steps).max(1)
            {
                self.activate_rule(idx, Some(format!("stall_warning:{loop_stall_steps}")));
            }
        }
    }

    /// Processes a completed tool invocation: performs early cancellation checks first, then
    /// updates per-rule counters and fires any matching runtime triggers.
    pub fn on_tool_executed(&mut self, outcome: ImprintToolOutcome<'_>) {
        if self.rules.is_empty() {
            return;
        }

        let cmd_str = outcome
            .arguments
            .get("command")
            .and_then(Value::as_str);
        let serialized_args = cmd_str
            .is_none()
            .then(|| serde_json::to_string(outcome.arguments).unwrap_or_default());

        let mut cancelled_this_call = vec![false; self.rules.len()];
        let mut args_matched_cancel = vec![false; self.rules.len()];

        // 1. Early cancellation (native tool match, args regex match, or opt-in ledger delta).
        for idx in 0..self.rules.len() {
            let tool_cancel = self.rules[idx]
                .spec
                .cancel_on_tools
                .iter()
                .any(|t| t == outcome.tool_name);
            let args_cancel = self.rules[idx].cancel_on_args_re.as_ref().is_some_and(|re| {
                if let Some(cmd) = cmd_str {
                    re.is_match(cmd)
                } else {
                    serialized_args
                        .as_deref()
                        .is_some_and(|s| re.is_match(s))
                }
            });
            args_matched_cancel[idx] = args_cancel;
            let delta_cancel =
                outcome.ledger_delta && self.rules[idx].spec.suppress_on_ledger_delta;

            if (tool_cancel || args_cancel || delta_cancel) && self.states[idx].remaining_turns > 0
            {
                self.states[idx].remaining_turns = 0;
                self.states[idx].cooldown_left = self.rules[idx].spec.cooldown_turns;
                self.states[idx].last_trigger_detail = None;
                cancelled_this_call[idx] = true;
            }
        }

        // 2. Collect generic spill tags & timeout/detach signal once per tool outcome.
        let timed_out_or_detached = is_timeout_or_auto_detached(&outcome);
        let detected_spill_tags = collect_spill_tags(&outcome);

        // 3. Single-pass RegexSet scan over head+tail window for ToolOutputRegex triggers.
        let mut regex_matched_rules = vec![false; self.rules.len()];
        if let Some(set) = &self.output_regex_set {
            scan_output_head_tail(
                outcome.output_content,
                self.config.output_scan_head_bytes,
                self.config.output_scan_tail_bytes,
                |slice| {
                    for pat_idx in set.matches(slice).iter() {
                        if let Some(&rule_idx) = self.output_regex_rule_indices.get(pat_idx) {
                            regex_matched_rules[rule_idx] = true;
                        }
                    }
                },
            );
        }

        // 4. Evaluate each rule's trigger condition.
        for idx in 0..self.rules.len() {
            if cancelled_this_call[idx] {
                if matches!(
                    self.rules[idx].spec.trigger,
                    ImprintTriggerSpec::FallbackToolStreak { .. }
                ) {
                    self.states[idx].consecutive_counter = 0;
                }
                continue;
            }
            if outcome.ledger_delta && self.rules[idx].spec.suppress_on_ledger_delta {
                if matches!(
                    self.rules[idx].spec.trigger,
                    ImprintTriggerSpec::FallbackToolStreak { .. }
                ) {
                    self.states[idx].consecutive_counter = 0;
                }
                continue;
            }

            let mut should_fire: Option<String> = None;
            match &self.rules[idx].spec.trigger {
                ImprintTriggerSpec::ToolError {
                    tool_names,
                    min_consecutive,
                } => {
                    if tool_name_matches(tool_names, outcome.tool_name) {
                        if outcome.is_error {
                            self.states[idx].consecutive_counter =
                                self.states[idx].consecutive_counter.saturating_add(1);
                            if self.states[idx].consecutive_counter >= (*min_consecutive).max(1) {
                                should_fire = Some(format!(
                                    "tool_error:{}:{}",
                                    outcome.tool_name, self.states[idx].consecutive_counter
                                ));
                            }
                        } else {
                            self.states[idx].consecutive_counter = 0;
                        }
                    }
                }
                ImprintTriggerSpec::ToolTimeoutOrDetached { tool_names } => {
                    if timed_out_or_detached && tool_name_matches(tool_names, outcome.tool_name) {
                        should_fire = Some(format!("timeout_or_detached:{}", outcome.tool_name));
                    }
                }
                ImprintTriggerSpec::OutputSpill { spill_tags } => {
                    if !detected_spill_tags.is_empty()
                        && (spill_tags.is_empty()
                            || spill_tags.iter().any(|wanted| {
                                let w = wanted.trim().to_ascii_lowercase();
                                !w.is_empty()
                                    && detected_spill_tags
                                        .iter()
                                        .any(|tag| tag == &w || tag.contains(&w))
                            }))
                    {
                        should_fire = Some(format!("output_spill:{}", outcome.tool_name));
                    }
                }
                ImprintTriggerSpec::ToolOutputRegex { tool_names, .. } => {
                    if regex_matched_rules[idx]
                        && tool_name_matches(tool_names, outcome.tool_name)
                    {
                        should_fire = Some(format!("output_regex:{}", outcome.tool_name));
                    }
                }
                ImprintTriggerSpec::FallbackToolStreak {
                    tool_names,
                    min_streak,
                } => {
                    if outcome.ledger_delta || args_matched_cancel[idx] {
                        self.states[idx].consecutive_counter = 0;
                    } else if tool_name_matches(tool_names, outcome.tool_name) {
                        self.states[idx].consecutive_counter =
                            self.states[idx].consecutive_counter.saturating_add(1);
                        if self.states[idx].consecutive_counter >= (*min_streak).max(1) {
                            should_fire = Some(format!(
                                "fallback_streak:{}:{}",
                                outcome.tool_name, self.states[idx].consecutive_counter
                            ));
                        }
                    } else {
                        self.states[idx].consecutive_counter = 0;
                    }
                }
                ImprintTriggerSpec::ContractRejected
                | ImprintTriggerSpec::StallWarning { .. }
                | ImprintTriggerSpec::GearFocusEnter
                | ImprintTriggerSpec::PostCompaction
                | ImprintTriggerSpec::WorkerColdStart => {}
            }

            if let Some(detail) = should_fire {
                self.activate_rule(idx, Some(detail));
            }
        }
    }

    /// Renders active imprints for the upcoming model turn, respecting wrap-up suppression,
    /// `require_tools_unlocked`, priority ordering, `max_active_per_turn`, decay, and cooldowns.
    pub fn render_for_turn(
        &mut self,
        is_wrapup: bool,
        visible_tools: Option<&BTreeSet<String>>,
    ) -> Vec<String> {
        if self.rules.is_empty() {
            return Vec::new();
        }

        let was_inactive: Vec<bool> = self
            .states
            .iter()
            .map(|st| st.remaining_turns == 0)
            .collect();

        let mut eligible: Vec<usize> = Vec::new();
        for (idx, (rule, st)) in self.rules.iter().zip(self.states.iter()).enumerate() {
            if st.remaining_turns == 0 {
                continue;
            }
            if is_wrapup && rule.spec.effective_suppress_during_wrapup() {
                continue;
            }
            if !tools_unlocked(&rule.spec.require_tools_unlocked, visible_tools) {
                continue;
            }
            eligible.push(idx);
        }

        // Highest priority first (`Critical > High > Normal`), stable order within ties.
        eligible.sort_by(|&a, &b| {
            self.rules[b]
                .spec
                .priority
                .cmp(&self.rules[a].spec.priority)
                .then_with(|| a.cmp(&b))
        });

        if let Some(limit) = self.config.max_active_per_turn {
            eligible.truncate(limit);
        }

        let mut rendered = Vec::with_capacity(eligible.len());
        for idx in eligible {
            let rule = &self.rules[idx];
            let st = &mut self.states[idx];
            let turns_left = st.remaining_turns;
            rendered.push(format!(
                "<skill_imprint id=\"{}\" skill=\"{}\" priority=\"{}\" turns_left=\"{turns_left}\">\n{}\n</skill_imprint>",
                rule.spec.id,
                rule.skill_name,
                rule.spec.priority.as_str(),
                rule.spec.body
            ));
            st.remaining_turns = st.remaining_turns.saturating_sub(1);
            if st.remaining_turns == 0 {
                st.cooldown_left = rule.spec.cooldown_turns;
            }
        }

        // Tick cooldowns strictly for rules that were already inactive before this turn.
        for (idx, st) in self.states.iter_mut().enumerate() {
            if was_inactive[idx] && st.cooldown_left > 0 {
                st.cooldown_left = st.cooldown_left.saturating_sub(1);
            }
        }

        rendered
    }

    fn activate_rule(&mut self, idx: usize, detail: Option<String>) {
        let rule = &self.rules[idx];
        let st = &mut self.states[idx];
        if st.remaining_turns > 0 {
            st.remaining_turns = rule.spec.effective_decay_turns();
            st.last_trigger_detail = detail;
            return;
        }
        if st.cooldown_left > 0 {
            return;
        }
        if let Some(max_fires) = rule.spec.max_fires_per_session
            && st.fire_count >= max_fires
        {
            return;
        }
        st.remaining_turns = rule.spec.effective_decay_turns();
        st.fire_count = st.fire_count.saturating_add(1);
        st.last_trigger_detail = detail;
    }
}

/// Computes the effective set of visible tool names from `ModelHookContext` (`tools` + `visible_tool_mask`).
/// Returns `None` only when neither a mask nor any tool specs are provided.
pub fn effective_visible_tool_names(
    tools: &[ToolSpec],
    visible_tool_mask: Option<&BTreeSet<String>>,
) -> Option<BTreeSet<String>> {
    match visible_tool_mask {
        Some(mask) => {
            if tools.is_empty() {
                Some(mask.clone())
            } else {
                Some(
                    tools
                        .iter()
                        .filter(|t| mask.contains(&t.name))
                        .map(|t| t.name.clone())
                        .collect(),
                )
            }
        }
        None => {
            if tools.is_empty() {
                None
            } else {
                Some(
                    tools
                        .iter()
                        .filter(|t| !t.deferred)
                        .map(|t| t.name.clone())
                        .collect(),
                )
            }
        }
    }
}

/// Appends non-empty dynamic blocks as a single coalesced ephemeral tail onto the trailing
/// `Role::User` message (or pushes one merged `ChatMessage::user` when the last message is not
/// `Role::User`). Never mutates `Role::System` or earlier messages (`PrefixStabilityGuard` epoch 0).
pub fn append_ephemeral_tail(messages: &mut Vec<ChatMessage>, blocks: &[String]) {
    let payload: Vec<&str> = blocks
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if payload.is_empty() {
        return;
    }
    let suffix = payload.join("\n");
    if let Some(last) = messages.last_mut()
        && matches!(last.role, Role::User)
    {
        if !last.content.is_empty() && !last.content.ends_with('\n') {
            last.content.push('\n');
        }
        last.content.push_str(&suffix);
    } else {
        messages.push(ChatMessage::user(suffix));
    }
}

/// Detects compaction transitions across turns without touching `crates/core/` by tracking
/// compaction-summary system messages and active message-list shrinks.
#[derive(Debug, Default)]
pub struct CompactionObserver {
    last_message_count: usize,
    last_compaction_sig: Option<String>,
}

impl CompactionObserver {
    pub fn observe(&mut self, messages: &[ChatMessage]) -> bool {
        let mut fired = false;
        let current_sig = messages
            .iter()
            .rev()
            .find(|m| crate::m05_context_hygiene::sticky_goal::is_summary_message(m))
            .map(|m| fnv1a_hex(m.content.as_bytes()));

        if let Some(sig) = current_sig
            && self.last_compaction_sig.as_deref() != Some(sig.as_str())
        {
            self.last_compaction_sig = Some(sig);
            fired = true;
        }
        if self.last_message_count > 0 && messages.len().saturating_add(2) < self.last_message_count
        {
            fired = true;
        }
        self.last_message_count = messages.len();
        fired
    }
}

fn tool_name_matches(allowed: &[String], tool_name: &str) -> bool {
    allowed.is_empty() || allowed.iter().any(|t| t == tool_name)
}

fn tools_unlocked(required: &[String], visible_tools: Option<&BTreeSet<String>>) -> bool {
    if required.is_empty() {
        return true;
    }
    match visible_tools {
        Some(vis) => required.iter().all(|req| vis.contains(req)),
        None => true,
    }
}

fn is_timeout_or_auto_detached(outcome: &ImprintToolOutcome<'_>) -> bool {
    let meta = outcome.output_metadata;
    if meta.get("timed_out").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let explicit_bg = meta
        .get("explicit_background")
        .and_then(Value::as_bool)
        == Some(true);
    if !explicit_bg && meta.get("auto_detached").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if outcome.output_content.contains("[AUTO-DETACHED") {
        return true;
    }
    if outcome.is_error {
        let lower = outcome.output_content.to_ascii_lowercase();
        if lower.contains("timed out") || lower.contains("timeout after") {
            return true;
        }
    }
    false
}

fn re_spill_marker() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\[Spill:\s*[^\]]*\]").expect("spill marker re"))
}

fn collect_spill_tags(outcome: &ImprintToolOutcome<'_>) -> BTreeSet<String> {
    let mut tags = BTreeSet::new();
    let meta = outcome.output_metadata;
    let content = outcome.output_content;

    let has_spill_meta = outcome.offloaded_path.is_some()
        || meta.contains_key("m13_spill_path")
        || meta.contains_key("m13_spill_abs_path");
    if has_spill_meta {
        tags.insert("spilled".to_owned());
    }
    if meta.get("truncated").and_then(Value::as_bool) == Some(true)
        || content.contains("[output truncated")
        || content.contains("lines omitted]")
        || content.contains("chars omitted from minified/long line")
    {
        tags.insert("truncated".to_owned());
    }
    if let Some(arr) = meta.get("spill_tags").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                tags.insert(s.to_ascii_lowercase());
            }
        }
    }
    if let Some(hint) = meta.get("m13_physical_hint").and_then(Value::as_str) {
        add_hint_tokens(&mut tags, hint);
    }

    for m in re_spill_marker().find_iter(content) {
        tags.insert("spilled".to_owned());
        let raw = m.as_str().trim_start_matches('[').trim_end_matches(']');
        if let Some((_, hint)) = raw.rsplit_once('|') {
            add_hint_tokens(&mut tags, hint);
        }
    }

    if has_spill_meta
        && let (Some(raw_b), Some(comp_b)) = (
            meta.get("m13_raw_bytes").and_then(Value::as_u64),
            meta.get("m13_compressed_bytes").and_then(Value::as_u64),
        )
        && comp_b < raw_b
    {
        tags.insert("truncated".to_owned());
    }

    tags
}

fn add_hint_tokens(tags: &mut BTreeSet<String>, hint: &str) {
    let lower = hint.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return;
    }
    if lower.contains("binary") {
        tags.insert("binary".to_owned());
    }
    if lower.contains("minified") || lower.contains("long-line") {
        tags.insert("minified".to_owned());
    }
    if lower.contains("offloaded") || lower.contains("l1") {
        tags.insert("offloaded".to_owned());
    }
    for part in lower.split([',', '/', ';', ' ']) {
        let tok = part.trim();
        if !tok.is_empty() {
            tags.insert(tok.to_owned());
        }
    }
}

fn scan_output_head_tail(
    content: &str,
    head_bytes: usize,
    tail_bytes: usize,
    mut f: impl FnMut(&str),
) {
    if content.is_empty() {
        return;
    }
    let total = content.len();
    if total <= head_bytes.saturating_add(tail_bytes) {
        f(content);
        return;
    }
    if head_bytes > 0 {
        let head_end = content.floor_char_boundary(head_bytes.min(total));
        if head_end > 0 {
            f(&content[..head_end]);
        }
    }
    if tail_bytes > 0 {
        let tail_start = content.ceil_char_boundary(total.saturating_sub(tail_bytes));
        if tail_start < total {
            f(&content[tail_start..]);
        }
    }
}

fn compute_rules_fingerprint(rules: &[CompiledImprintRule]) -> String {
    let mut buf = String::new();
    for r in rules {
        buf.push_str(&r.skill_name);
        buf.push(':');
        buf.push_str(&r.spec.id);
        buf.push(':');
        if let ImprintTriggerSpec::ToolOutputRegex { regex, .. } = &r.spec.trigger {
            buf.push_str(regex);
        }
        buf.push('\n');
    }
    fnv1a_hex(buf.as_bytes())
}

#[cfg(test)]
#[path = "imprints_tests.rs"]
mod tests;
