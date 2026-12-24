//! Domain-agnostic recency imprint specification, compilation, and session coordinator.
//!
//! Guarantees:
//! - **100% Domain-Agnostic**: Zero domain keywords, zero hardcoded external CLI tool names,
//!   and zero file extension whitelists in Rust. All regexes, command skeletons, and tool
//!   patterns are declared declaratively in `SKILL.md` YAML frontmatter.
//! - **Zero KV-Cache Prefix Drift (`PrefixStabilityGuard` epoch 0)**: Never mutates
//!   `static_system_prefix` or `tools`. Active imprints render strictly as an ephemeral
//!   coalesced tail merged into the trailing `Role::User` message via [`append_ephemeral_tail`].
//! - **Context-Gated & History-Suppressed Recency**: Rules may optionally require observed task
//!   context or tool output (`require_context_regex`) before activating, and may be permanently
//!   suppressed for the session when prior invocation history or an executed tool call matches
//!   `suppress_on_history_regex`.

#[path = "imprints_match.rs"]
mod matching;
#[path = "imprints_spec.rs"]
mod spec;

use std::collections::{BTreeMap, BTreeSet};

use regex::RegexSet;
use serde_json::Value;

pub use matching::{
    CompactionObserver, StandaloneActivityObserver, append_ephemeral_tail,
    append_persistent_plugin_tail, effective_visible_tool_names, extract_user_context_text,
    is_internal_plugin_context_message, strip_harness_injected_blocks,
};
pub use spec::{
    CompiledImprintRule, DEFAULT_COOLDOWN_TURNS, DEFAULT_DECAY_TURNS,
    DEFAULT_MIN_CONSECUTIVE_ERRORS, DEFAULT_MIN_FALLBACK_STREAK, DEFAULT_MIN_STALL_STEPS,
    DEFAULT_OUTPUT_SCAN_HEAD_BYTES, DEFAULT_OUTPUT_SCAN_TAIL_BYTES, DEFAULT_SUPPRESS_WINDOW_TURNS,
    ImprintCoordinatorConfig, ImprintPriority, ImprintRuleStateSnapshot, ImprintToolOutcome,
    ImprintTriggerSpec, SkillImprintMode, SkillImprintSpec, SuppressionScope,
    compile_skill_imprints, filter_imprints_by_mode,
};

use matching::{
    DEFAULT_TARGET_KEY, collect_spill_tags, extract_target_keys, is_target_suppressed,
    is_timeout_or_auto_detached, matches_tool_call_text, scan_output_head_tail, tool_name_matches,
    tools_unlocked,
};
use spec::compute_rules_fingerprint;

#[derive(Clone, Debug, Default)]
struct RuleRuntimeState {
    remaining_turns: u32,
    cooldown_left: u32,
    fire_count: u32,
    consecutive_counter: usize,
    context_matched: bool,
    suppressed_by_history: bool,
    suppressed_targets: BTreeSet<String>,
    target_fire_counts: BTreeMap<String, u32>,
    active_targets: Vec<String>,
    last_suppressed_turn: Option<u32>,
    last_trigger_detail: Option<String>,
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
    cold_start_seen: bool,
    current_turn: u32,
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
            cold_start_seen: false,
            current_turn: 0,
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
                context_matched: st.context_matched,
                suppressed_by_history: st.suppressed_by_history,
                suppressed_targets: st.suppressed_targets.clone(),
                last_suppressed_turn: st.last_suppressed_turn,
            })
            .collect()
    }

    /// Synchronizes active compiled rules while preserving runtime decay/cooldown/fire/gate state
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
            let mut st = prev_states.remove(&rule.spec.id).unwrap_or_default();
            if rule.require_context_re.is_none() {
                st.context_matched = true;
            }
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

    /// Evaluates `require_context_re` for rules not yet unlocked against observed task/slice
    /// context text. Never pass `SKILL.md` body or `static_system_prefix`.
    pub fn observe_context(&mut self, text: &str) {
        if text.is_empty() || self.rules.is_empty() {
            return;
        }
        for idx in 0..self.rules.len() {
            if self.states[idx].context_matched || self.states[idx].suppressed_by_history {
                continue;
            }
            if let Some(re) = &self.rules[idx].require_context_re
                && re.is_match(text)
            {
                self.states[idx].context_matched = true;
                if self.cold_start_seen
                    && matches!(
                        self.rules[idx].spec.trigger,
                        ImprintTriggerSpec::WorkerColdStart
                    )
                {
                    self.activate_rule(idx, Some("context_unlocked:observe_context".to_owned()));
                }
            }
        }
    }

    /// Evaluates `suppress_on_history_re` against prior invocation history text according to each
    /// rule's [`SuppressionScope`], cancelling active turns where applicable.
    /// Never pass `SKILL.md` body or `static_system_prefix`.
    pub fn observe_history(&mut self, text: &str) {
        if text.is_empty() || self.rules.is_empty() {
            return;
        }
        for idx in 0..self.rules.len() {
            let scope = self.rules[idx].spec.suppression_scope;
            if scope == SuppressionScope::Session && self.states[idx].suppressed_by_history {
                continue;
            }
            let Some(re) = self.rules[idx].suppress_on_history_re.as_ref() else {
                continue;
            };
            if !re.is_match(text) {
                continue;
            }
            match scope {
                SuppressionScope::Session => {
                    self.states[idx].suppressed_by_history = true;
                    self.states[idx].consecutive_counter = 0;
                    if self.states[idx].remaining_turns > 0 {
                        self.states[idx].remaining_turns = 0;
                        self.states[idx].last_trigger_detail = None;
                    }
                }
                SuppressionScope::Target => {
                    let mut matched_targets = Vec::new();
                    for line in text.lines() {
                        if re.is_match(line) {
                            matched_targets.extend(extract_target_keys(line));
                        }
                    }
                    if matched_targets.is_empty() {
                        matched_targets = extract_target_keys(text);
                    }
                    self.suppress_rule_for_targets(idx, &matched_targets);
                }
                SuppressionScope::RollingWindow => {
                    self.states[idx].last_suppressed_turn = Some(self.current_turn);
                    self.states[idx].consecutive_counter = 0;
                    if self.states[idx].remaining_turns > 0 {
                        self.states[idx].remaining_turns = 0;
                        self.states[idx].last_trigger_detail = None;
                    }
                }
            }
        }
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
        self.cold_start_seen = true;
        for idx in 0..self.rules.len() {
            if matches!(self.rules[idx].spec.trigger, ImprintTriggerSpec::WorkerColdStart) {
                self.activate_rule(idx, Some("worker_cold_start".to_owned()));
            }
        }
    }

    pub fn on_session_resume(&mut self) {
        for idx in 0..self.rules.len() {
            if matches!(self.rules[idx].spec.trigger, ImprintTriggerSpec::SessionResume) {
                self.activate_rule(idx, Some("session_resume".to_owned()));
            }
        }
    }

    pub fn on_zero_variance_streak(&mut self, streak: usize) {
        if streak == 0 {
            return;
        }
        for idx in 0..self.rules.len() {
            if let ImprintTriggerSpec::ZeroVarianceStreak { min_steps } =
                &self.rules[idx].spec.trigger
                && streak >= (*min_steps).max(1)
            {
                self.activate_rule(idx, Some(format!("zero_variance_streak:{streak}")));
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

    /// Processes a completed tool invocation: performs history suppression and early cancellation
    /// first, dynamically unlocks context-gated rules from output head+tail (`8KB+8KB`), then
    /// updates per-rule counters and fires any matching runtime triggers.
    pub fn on_tool_executed(&mut self, outcome: ImprintToolOutcome<'_>) {
        if self.rules.is_empty() {
            return;
        }

        let cmd_str = outcome
            .arguments
            .get("command")
            .and_then(Value::as_str);
        let needs_serialized = self.rules.iter().any(|r| {
            r.suppress_on_history_re.is_some()
                || r.spec.suppression_scope == SuppressionScope::Target
                || (cmd_str.is_none()
                    && (r.cancel_on_args_re.is_some() || r.trigger_args_re.is_some()))
        });
        let serialized_args = if needs_serialized {
            serde_json::to_string(outcome.arguments).unwrap_or_default()
        } else {
            String::new()
        };
        let has_target_scoped_rule = self
            .rules
            .iter()
            .any(|r| r.spec.suppression_scope == SuppressionScope::Target);
        let call_targets: Vec<String> = if has_target_scoped_rule {
            let primary_text = cmd_str.unwrap_or(serialized_args.as_str());
            let mut extracted = extract_target_keys(primary_text);
            if extracted.len() == 1
                && extracted[0] == DEFAULT_TARGET_KEY
                && !outcome.output_content.is_empty()
            {
                let mut out_keys = BTreeSet::new();
                scan_output_head_tail(
                    outcome.output_content,
                    self.config.output_scan_head_bytes,
                    self.config.output_scan_tail_bytes,
                    |slice| {
                        for k in extract_target_keys(slice) {
                            if k != DEFAULT_TARGET_KEY {
                                out_keys.insert(k);
                            }
                        }
                    },
                );
                if !out_keys.is_empty() {
                    extracted = out_keys.into_iter().collect();
                }
            }
            extracted
        } else {
            Vec::new()
        };

        let mut suppressed_this_call = vec![false; self.rules.len()];
        let mut args_matched_cancel = vec![false; self.rules.len()];

        // 1. Scoped history suppression & early cancellation checks.
        for idx in 0..self.rules.len() {
            if let Some(re) = &self.rules[idx].suppress_on_history_re
                && matches_tool_call_text(re, outcome.tool_name, cmd_str, &serialized_args)
            {
                match self.rules[idx].spec.suppression_scope {
                    SuppressionScope::Session => {
                        self.states[idx].suppressed_by_history = true;
                        self.states[idx].consecutive_counter = 0;
                        if self.states[idx].remaining_turns > 0 {
                            self.states[idx].remaining_turns = 0;
                            self.states[idx].last_trigger_detail = None;
                        }
                    }
                    SuppressionScope::Target => {
                        self.suppress_rule_for_targets(idx, &call_targets);
                    }
                    SuppressionScope::RollingWindow => {
                        self.states[idx].last_suppressed_turn = Some(self.current_turn);
                        self.states[idx].consecutive_counter = 0;
                        if self.states[idx].remaining_turns > 0 {
                            self.states[idx].remaining_turns = 0;
                            self.states[idx].last_trigger_detail = None;
                        }
                    }
                }
                suppressed_this_call[idx] = true;
                continue;
            }

            let tool_cancel = self.rules[idx]
                .spec
                .cancel_on_tools
                .iter()
                .any(|t| t == outcome.tool_name);
            let args_cancel = self.rules[idx].cancel_on_args_re.as_ref().is_some_and(|re| {
                if let Some(cmd) = cmd_str {
                    re.is_match(cmd)
                } else {
                    !serialized_args.is_empty() && re.is_match(&serialized_args)
                }
            });
            args_matched_cancel[idx] = args_cancel;
            let delta_cancel =
                outcome.ledger_delta && self.rules[idx].spec.suppress_on_ledger_delta;

            if tool_cancel || args_cancel || delta_cancel {
                suppressed_this_call[idx] = true;
                if self.states[idx].remaining_turns > 0 {
                    self.states[idx].remaining_turns = 0;
                    self.states[idx].cooldown_left = self.rules[idx].spec.cooldown_turns;
                    self.states[idx].last_trigger_detail = None;
                }
            }
        }

        // 2. Dynamically unlock context-gated rules against tool output head+tail (8KB+8KB).
        let mut newly_unlocked_context = vec![false; self.rules.len()];
        let has_unmatched_context = self.rules.iter().zip(self.states.iter()).any(|(r, st)| {
            r.require_context_re.is_some() && !st.context_matched && !st.suppressed_by_history
        });
        if has_unmatched_context && !outcome.output_content.is_empty() {
            scan_output_head_tail(
                outcome.output_content,
                self.config.output_scan_head_bytes,
                self.config.output_scan_tail_bytes,
                |slice| {
                    for idx in 0..self.rules.len() {
                        if self.states[idx].context_matched
                            || self.states[idx].suppressed_by_history
                        {
                            continue;
                        }
                        if let Some(re) = &self.rules[idx].require_context_re
                            && re.is_match(slice)
                        {
                            self.states[idx].context_matched = true;
                            newly_unlocked_context[idx] = true;
                        }
                    }
                },
            );
        }

        // 3. Collect generic spill tags, timeout/detach signal, and exit code once per outcome.
        let timed_out_or_detached = is_timeout_or_auto_detached(&outcome);
        let detected_spill_tags = collect_spill_tags(&outcome);
        let exit_code: Option<i32> = outcome
            .output_metadata
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let output_is_empty = outcome.output_content.trim().is_empty();

        // 4. Single-pass RegexSet scan over head+tail window for ToolOutputRegex triggers.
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

        // 5. Evaluate each rule's trigger condition.
        for idx in 0..self.rules.len() {
            if suppressed_this_call[idx] || self.states[idx].suppressed_by_history {
                if matches!(
                    self.rules[idx].spec.trigger,
                    ImprintTriggerSpec::FallbackToolStreak { .. }
                        | ImprintTriggerSpec::ToolError { .. }
                ) {
                    self.states[idx].consecutive_counter = 0;
                }
                continue;
            }

            let rule_busy =
                self.states[idx].remaining_turns > 0 || self.states[idx].cooldown_left > 0;
            let mut should_fire: Option<String> = None;
            match &self.rules[idx].spec.trigger {
                ImprintTriggerSpec::ToolError {
                    tool_names,
                    min_consecutive,
                } => {
                    if rule_busy {
                        self.states[idx].consecutive_counter = 0;
                    } else if tool_name_matches(tool_names, outcome.tool_name) {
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
                        let args_ok = self.rules[idx].trigger_args_re.as_ref().is_none_or(|re| {
                            if let Some(cmd) = cmd_str {
                                re.is_match(cmd)
                            } else {
                                !serialized_args.is_empty() && re.is_match(&serialized_args)
                            }
                        });
                        if args_ok {
                            should_fire = Some(format!("output_regex:{}", outcome.tool_name));
                        }
                    }
                }
                ImprintTriggerSpec::FallbackToolStreak {
                    tool_names,
                    min_streak,
                } => {
                    if rule_busy || outcome.ledger_delta || args_matched_cancel[idx] {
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
                ImprintTriggerSpec::WorkerColdStart => {
                    if self.cold_start_seen && newly_unlocked_context[idx] {
                        should_fire = Some(format!("context_unlocked:{}", outcome.tool_name));
                    }
                }
                ImprintTriggerSpec::ToolCallOutcome {
                    tool_names,
                    exit_codes,
                    empty_output,
                    ..
                } => {
                    if !rule_busy && tool_name_matches(tool_names, outcome.tool_name) {
                        let args_ok = self.rules[idx].trigger_args_re.as_ref().is_none_or(|re| {
                            if let Some(cmd) = cmd_str {
                                re.is_match(cmd)
                            } else {
                                !serialized_args.is_empty() && re.is_match(&serialized_args)
                            }
                        });
                        let exit_ok = exit_codes.is_empty()
                            || exit_code.is_some_and(|c| exit_codes.contains(&c));
                        let empty_ok = empty_output.is_none_or(|want| output_is_empty == want);
                        if args_ok && exit_ok && empty_ok {
                            should_fire = Some(format!(
                                "tool_call_outcome:{}:exit={:?}",
                                outcome.tool_name, exit_code
                            ));
                        }
                    }
                }
                ImprintTriggerSpec::ContractRejected
                | ImprintTriggerSpec::StallWarning { .. }
                | ImprintTriggerSpec::GearFocusEnter
                | ImprintTriggerSpec::PostCompaction
                | ImprintTriggerSpec::SessionResume
                | ImprintTriggerSpec::ZeroVarianceStreak { .. } => {}
            }

            if let Some(detail) = should_fire
                && self.activate_rule_for_targets(idx, Some(detail), &call_targets)
            {
                self.states[idx].consecutive_counter = 0;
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
            if st.remaining_turns == 0 || st.suppressed_by_history {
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
        self.current_turn = self.current_turn.saturating_add(1);

        rendered
    }

    fn suppress_rule_for_targets(&mut self, idx: usize, targets: &[String]) {
        let st = &mut self.states[idx];
        for target in targets {
            st.suppressed_targets.insert(target.clone());
        }
        st.consecutive_counter = 0;
        if st.remaining_turns > 0 {
            let active_all_suppressed = st.active_targets.is_empty()
                || st
                    .active_targets
                    .iter()
                    .all(|t| is_target_suppressed(&st.suppressed_targets, t));
            if active_all_suppressed {
                st.remaining_turns = 0;
                st.last_trigger_detail = None;
                st.active_targets.clear();
            }
        }
    }

    fn activate_rule(&mut self, idx: usize, detail: Option<String>) -> bool {
        self.activate_rule_for_targets(idx, detail, &[])
    }

    fn activate_rule_for_targets(
        &mut self,
        idx: usize,
        detail: Option<String>,
        targets: &[String],
    ) -> bool {
        let rule = &self.rules[idx];
        let st = &mut self.states[idx];
        if st.suppressed_by_history {
            return false;
        }
        if rule.require_context_re.is_some() && !st.context_matched {
            return false;
        }
        // Never refresh/re-pin an already-active rule: let it decay cleanly to 0 and enter
        // cooldown so recurring triggers cannot bypass cooldown_turns or fire caps.
        if st.remaining_turns > 0 || st.cooldown_left > 0 {
            return false;
        }
        match rule.spec.suppression_scope {
            SuppressionScope::Session => {
                if let Some(max_fires) = rule.spec.max_fires_per_session
                    && st.fire_count >= max_fires
                {
                    return false;
                }
                st.active_targets.clear();
            }
            SuppressionScope::Target => {
                let effective_targets: Vec<String> = if targets.is_empty() {
                    vec![DEFAULT_TARGET_KEY.to_owned()]
                } else {
                    targets.to_vec()
                };
                let eligible_targets: Vec<String> = effective_targets
                    .into_iter()
                    .filter(|t| {
                        !is_target_suppressed(&st.suppressed_targets, t)
                            && rule.spec.max_fires_per_session.is_none_or(|max| {
                                st.target_fire_counts.get(t).copied().unwrap_or(0) < max
                            })
                    })
                    .collect();
                if eligible_targets.is_empty() {
                    return false;
                }
                for t in &eligible_targets {
                    let count = st.target_fire_counts.entry(t.clone()).or_insert(0);
                    *count = count.saturating_add(1);
                }
                st.active_targets = eligible_targets;
            }
            SuppressionScope::RollingWindow => {
                if let Some(last_suppressed) = st.last_suppressed_turn
                    && self.current_turn.saturating_sub(last_suppressed)
                        < rule.spec.effective_suppress_window_turns()
                {
                    return false;
                }
                if let Some(max_fires) = rule.spec.max_fires_per_session
                    && st.fire_count >= max_fires
                {
                    return false;
                }
                st.active_targets.clear();
            }
        }
        st.remaining_turns = rule.spec.effective_decay_turns();
        st.fire_count = st.fire_count.saturating_add(1);
        st.last_trigger_detail = detail;
        true
    }
}

#[cfg(test)]
#[path = "imprints_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "imprints_context_tests.rs"]
mod context_tests;

#[cfg(test)]
#[path = "imprints_deep_lateral_tests.rs"]
mod deep_lateral_tests;
