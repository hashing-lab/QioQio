//! Declarative recency imprint specification types, YAML schema, and regex compilation.
//!
//! Strictly 100% domain-agnostic: zero domain keywords, external tool names, or extension lists.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use qioqio_core::fnv1a_hex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_DECAY_TURNS: u32 = 2;
pub const DEFAULT_COOLDOWN_TURNS: u32 = 4;
pub const DEFAULT_SUPPRESS_WINDOW_TURNS: u32 = 12;
pub const DEFAULT_OUTPUT_SCAN_HEAD_BYTES: usize = 8_192;
pub const DEFAULT_OUTPUT_SCAN_TAIL_BYTES: usize = 8_192;
pub const DEFAULT_MIN_CONSECUTIVE_ERRORS: usize = 1;
pub const DEFAULT_MIN_FALLBACK_STREAK: usize = 3;
pub const DEFAULT_MIN_STALL_STEPS: usize = 2;
pub const DEFAULT_MIN_ZERO_VARIANCE_STEPS: usize = 6;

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

fn default_min_zero_variance_steps() -> usize {
    DEFAULT_MIN_ZERO_VARIANCE_STEPS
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
    /// Triggered when a matching tool's output head+tail scan matches `regex` (and optional
    /// `args_regex` matches the command/serialized arguments).
    ToolOutputRegex {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_names: Vec<String>,
        regex: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args_regex: Option<String>,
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
    /// Triggered once when a cold worker begins its slice (or when a context-gated cold-start
    /// card dynamically matches observed context mid-session).
    WorkerColdStart,
    /// Triggered once at the start of a resumed session (when prior persisted ledger state exists).
    SessionResume,
    /// Triggered when a completed tool call matches `tool_names`, optional `args_regex`,
    /// optional `exit_codes`, and/or `empty_output`.
    ToolCallOutcome {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_names: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args_regex: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exit_codes: Vec<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        empty_output: Option<bool>,
    },
    /// Triggered when consecutive non-delta tool steps with homogeneous output structure reach `min_steps`.
    ZeroVarianceStreak {
        #[serde(default = "default_min_zero_variance_steps")]
        min_steps: usize,
    },
}

/// Controls how `suppress_on_history_regex` and `max_fires_per_session` (`max_fires_per_target`)
/// scope suppression across long multi-target sessions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuppressionScope {
    /// Session-wide permanent suppression and session-wide fire cap (default, backward compatible).
    #[default]
    Session,
    /// Target-scoped suppression and per-target fire cap keyed by syntactic target identifiers
    /// extracted from command/output (URL origin, IPv4[:port], `--scope <token>`).
    Target,
    /// Rolling-window suppression: history suppression silences the rule for
    /// `suppress_window_turns` turns and automatically re-arms thereafter.
    RollingWindow,
}

impl SuppressionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Target => "target",
            Self::RollingWindow => "rolling_window",
        }
    }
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
    /// Under `suppression_scope: target`, applies per extracted target (`max_fires_per_target`).
    #[serde(default, alias = "max_fires_per_target", skip_serializing_if = "Option::is_none")]
    pub max_fires_per_session: Option<u32>,
    /// Controls whether history suppression and fire caps apply per session, per syntactic target,
    /// or over a rolling turn window.
    #[serde(default)]
    pub suppression_scope: SuppressionScope,
    /// Turn window for `suppression_scope: rolling_window` (defaults to 12 turns when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppress_window_turns: Option<u32>,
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
    /// Optional context-gating regex: when set, this rule cannot activate until observed task
    /// context or tool output matches the pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_context_regex: Option<String>,
    /// Optional history-suppression regex: scoped by `suppression_scope` (session-wide by default,
    /// per-target under `target`, or temporary turn window under `rolling_window`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppress_on_history_regex: Option<String>,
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

    pub fn effective_suppress_window_turns(&self) -> u32 {
        self.suppress_window_turns
            .unwrap_or(DEFAULT_SUPPRESS_WINDOW_TURNS)
            .max(1)
    }
}

/// Controls which declarative recency imprints are active at runtime (default: `Full`).
///
/// - `Full`: All declared imprints active (both proactive `worker_cold_start` and reactive).
/// - `ReactiveOnly`: Drops proactive `worker_cold_start` imprints while keeping stall, error,
///   spill, zero-variance, and contract-rejection recovery imprints active.
/// - `Off`: Disables all recency imprints (command guards and `skill_load` appendices remain active).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillImprintMode {
    #[default]
    Full,
    ReactiveOnly,
    Off,
}

impl SkillImprintMode {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" | "all" | "on" | "true" | "1" => Some(Self::Full),
            "reactive_only" | "reactive" | "stall_only" | "on_stall" => Some(Self::ReactiveOnly),
            "off" | "none" | "disabled" | "false" | "0" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::ReactiveOnly => "reactive_only",
            Self::Off => "off",
        }
    }

    pub fn allows_trigger(self, trigger: &ImprintTriggerSpec) -> bool {
        match self {
            Self::Full => true,
            Self::ReactiveOnly => !matches!(trigger, ImprintTriggerSpec::WorkerColdStart),
            Self::Off => false,
        }
    }
}

/// Filters compiled imprint rules according to the configured [`SkillImprintMode`].
pub fn filter_imprints_by_mode(
    rules: Vec<CompiledImprintRule>,
    mode: SkillImprintMode,
) -> Vec<CompiledImprintRule> {
    match mode {
        SkillImprintMode::Full => rules,
        SkillImprintMode::ReactiveOnly => rules
            .into_iter()
            .filter(|r| mode.allows_trigger(&r.spec.trigger))
            .collect(),
        SkillImprintMode::Off => Vec::new(),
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

/// Compiled imprint rule bound to its owning skill with precompiled optional regex gates.
#[derive(Clone, Debug)]
pub struct CompiledImprintRule {
    pub skill_name: String,
    pub spec: SkillImprintSpec,
    pub cancel_on_args_re: Option<Regex>,
    pub trigger_args_re: Option<Regex>,
    pub require_context_re: Option<Regex>,
    pub suppress_on_history_re: Option<Regex>,
}

fn compile_strict_optional_regex(
    skill_name: &str,
    rule_id: &str,
    field_name: &str,
    raw: Option<&str>,
) -> Result<Option<Regex>, ()> {
    let Some(pat) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match Regex::new(pat) {
        Ok(re) => Ok(Some(re)),
        Err(err) => {
            tracing::warn!(
                skill = %skill_name,
                id = %rule_id,
                field = %field_name,
                pattern = %pat,
                error = %err,
                "skipping imprint with invalid regex gate"
            );
            Err(())
        }
    }
}

/// Compiles declarative `SkillImprintSpec` entries from a `SKILL.md`, skipping malformed entries
/// with a warning rather than aborting skill loading or silently dropping regex gates.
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
        let trigger_args_re = match &raw.trigger {
            ImprintTriggerSpec::ToolCallOutcome { args_regex, .. }
            | ImprintTriggerSpec::ToolOutputRegex { args_regex, .. } => {
                match compile_strict_optional_regex(
                    skill_name,
                    &id,
                    "trigger.args_regex",
                    args_regex.as_deref(),
                ) {
                    Ok(re) => re,
                    Err(()) => continue,
                }
            }
            _ => None,
        };
        let Ok(require_context_re) = compile_strict_optional_regex(
            skill_name,
            &id,
            "require_context_regex",
            raw.require_context_regex.as_deref(),
        ) else {
            continue;
        };
        let Ok(suppress_on_history_re) = compile_strict_optional_regex(
            skill_name,
            &id,
            "suppress_on_history_regex",
            raw.suppress_on_history_regex.as_deref(),
        ) else {
            continue;
        };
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
            trigger_args_re,
            require_context_re,
            suppress_on_history_re,
        });
    }
    out
}

/// Pure observable tool outcome fed into [`super::RecencyImprintCoordinator::on_tool_executed`].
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

/// Read-only snapshot of a rule's runtime state for diagnostics and tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImprintRuleStateSnapshot {
    pub id: String,
    pub remaining_turns: u32,
    pub cooldown_left: u32,
    pub fire_count: u32,
    pub context_matched: bool,
    pub suppressed_by_history: bool,
    pub suppressed_targets: BTreeSet<String>,
    pub last_suppressed_turn: Option<u32>,
}

pub(crate) fn compute_rules_fingerprint(rules: &[CompiledImprintRule]) -> String {
    let mut buf = String::new();
    for r in rules {
        buf.push_str(&r.skill_name);
        buf.push(':');
        buf.push_str(&r.spec.id);
        buf.push(':');
        if let ImprintTriggerSpec::ToolOutputRegex {
            regex, args_regex, ..
        } = &r.spec.trigger
        {
            buf.push_str(regex);
            if let Some(pat) = args_regex {
                buf.push(':');
                buf.push_str(pat);
            }
        } else if let ImprintTriggerSpec::ToolCallOutcome {
            args_regex,
            exit_codes,
            empty_output,
            ..
        } = &r.spec.trigger
        {
            if let Some(pat) = args_regex {
                buf.push_str(pat);
            }
            buf.push_str(&format!("{exit_codes:?}:{empty_output:?}"));
        } else if let ImprintTriggerSpec::ZeroVarianceStreak { min_steps } = &r.spec.trigger {
            buf.push_str(&format!("zv:{min_steps}"));
        } else if matches!(r.spec.trigger, ImprintTriggerSpec::SessionResume) {
            buf.push_str("session_resume");
        }
        buf.push(':');
        if let Some(pat) = &r.spec.require_context_regex {
            buf.push_str(pat);
        }
        buf.push(':');
        if let Some(pat) = &r.spec.suppress_on_history_regex {
            buf.push_str(pat);
        }
        buf.push(':');
        buf.push_str(r.spec.suppression_scope.as_str());
        if let Some(win) = r.spec.suppress_window_turns {
            buf.push_str(&format!(":{win}"));
        }
        buf.push('\n');
    }
    fnv1a_hex(buf.as_bytes())
}
