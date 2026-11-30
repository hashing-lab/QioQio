//! Numbers behind the output-ceiling manager: tiers, probe and raise arithmetic, the
//! context headroom clamp and the input token estimate. Pure functions only.

use std::time::Duration;

use qioqio_core::{LlmRequest, ReasoningEffort};
use serde_json::Value;

/// Lifetime of a learned record.
pub const DEFAULT_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Cap asked for on mandatory/gateway endpoints for a model nothing is known about.
pub const TIER_DEFAULT_TOKENS: u32 = 32_768;
/// Same, under `high`/`max` reasoning effort.
pub const TIER_REASONING_TOKENS: u32 = 64_000;
/// Highest cap the manager climbs to on its own.
pub const TIER_MAX_PROBE_TOKENS: u32 = 128_000;
/// Non-reasoning headroom a cap keeps above an extended-thinking budget.
pub const REASONING_OUTPUT_RESERVE_TOKENS: u32 = 16_384;
/// Floor for halving a rejected cap.
pub const PROBE_FLOOR_TOKENS: u32 = 4_096;
/// Input tokens held back so `input + max_tokens` never fills the whole window.
pub const HEADROOM_RESERVE_TOKENS: u64 = 1_024;
/// Smallest cap the headroom clamp may produce.
pub const MIN_HEADROOM_TOKENS: u64 = 1_024;
/// Downward probes allowed per request.
pub const DEFAULT_MAX_PROBE_RETRIES: u8 = 2;
/// Tag of the error raised when probing is exhausted; never a failover cause.
pub const OUTPUT_CEILING_ERROR_TAG: &str = "[permanent:output_ceiling]";
// Long-lived models with a fixed, documented output limit. Only here to spare them one
// probe round-trip; anything not listed is learned at runtime.
const LEGACY_FIXED_OUTPUT: &[(&str, u32)] = &[
    ("claude-3-opus", 4_096),
    ("claude-3-haiku", 4_096),
    ("claude-3-sonnet", 4_096),
    ("claude-3-5-haiku", 8_192),
    ("claude-3-5-sonnet", 8_192),
];

const REQUEST_FRAMING_UNITS: u64 = 4;
const MESSAGE_FRAMING_UNITS: u64 = 4;
const TOOL_CALL_FRAMING_UNITS: u64 = 4;
const TOOL_SPEC_FRAMING_UNITS: u64 = 8;

/// Units of one character for estimation: ASCII counts once, everything else four times
/// (CJK is roughly a token per character, so this errs on the safe side).
pub fn text_token_units(text: &str) -> u64 {
    text.chars()
        .map(|c| if c.is_ascii() { 1 } else { 4 })
        .sum()
}

fn json_token_units(value: &Value) -> u64 {
    serde_json::to_string(value)
        .map(|s| text_token_units(&s))
        .unwrap_or(0)
}

/// Conservative token estimate of everything a request sends as input.
pub fn estimate_input_tokens(req: &LlmRequest) -> u64 {
    let mut units = REQUEST_FRAMING_UNITS + text_token_units(&req.static_system_prefix);
    for msg in &req.messages {
        units += MESSAGE_FRAMING_UNITS + text_token_units(&msg.content);
        if let Some(reasoning) = &msg.reasoning_content {
            units += text_token_units(reasoning);
        }
        if let Some(tool_name) = &msg.tool_name {
            units += text_token_units(tool_name);
        }
        for call in &msg.tool_calls {
            units += TOOL_CALL_FRAMING_UNITS
                + text_token_units(&call.name)
                + json_token_units(&call.arguments);
        }
    }
    for tool in req.effective_tools() {
        units += TOOL_SPEC_FRAMING_UNITS
            + text_token_units(&tool.name)
            + text_token_units(&tool.description)
            + json_token_units(&Value::Object(
                tool.parameters_schema
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ));
    }
    units.div_ceil(4)
}

/// `headroom = window - (estimated_input + 1024)`, never below `1024`.
pub fn headroom_tokens(context_window: u64, estimated_input_tokens: u64) -> u64 {
    context_window
        .saturating_sub(estimated_input_tokens.saturating_add(HEADROOM_RESERVE_TOKENS))
        .max(MIN_HEADROOM_TOKENS)
}

/// Applies `effective = desired.min(headroom)`; the flag tells whether it changed anything.
pub fn clamp_to_headroom(
    desired: u32,
    context_window: Option<u64>,
    estimated_input_tokens: u64,
) -> (u32, bool) {
    let Some(window) = context_window else {
        return (desired, false);
    };
    let headroom = u32::try_from(headroom_tokens(window, estimated_input_tokens))
        .unwrap_or(u32::MAX);
    if headroom < desired {
        (headroom, true)
    } else {
        (desired, false)
    }
}

/// Next cap to try after `rejected` was refused: the declared limit when the server
/// named one, otherwise half, never under the floor.
pub fn next_probe_value(rejected: u32, declared: Option<u32>) -> Option<u32> {
    if let Some(declared) = declared.filter(|d| *d < rejected) {
        return Some(declared.max(1));
    }
    let halved = (rejected / 2).max(PROBE_FLOOR_TOKENS);
    (halved < rejected).then_some(halved)
}

/// Next tier to try after a `FinishReason::Length` at `current`, or `None` at the top.
pub fn next_raise_tier(current: u32, hard_cap: Option<u32>) -> Option<u32> {
    let tier = if current < TIER_REASONING_TOKENS {
        TIER_REASONING_TOKENS
    } else if current < TIER_MAX_PROBE_TOKENS {
        TIER_MAX_PROBE_TOKENS
    } else {
        return None;
    };
    let next = hard_cap.map_or(tier, |cap| tier.min(cap));
    (next > current).then_some(next)
}

pub(super) fn legacy_fixed_output(model: &str) -> Option<u32> {
    LEGACY_FIXED_OUTPUT
        .iter()
        .find(|(prefix, _)| model.starts_with(prefix))
        .map(|(_, cap)| *cap)
}

/// P4 starting cap for a request: the reasoning tier, always above a thinking budget
/// plus its reserve.
pub fn probe_start_tier(
    effort: Option<ReasoningEffort>,
    thinking_budget_tokens: Option<u32>,
) -> u32 {
    let tier = match effort {
        Some(ReasoningEffort::High | ReasoningEffort::Max) => TIER_REASONING_TOKENS,
        _ => TIER_DEFAULT_TOKENS,
    };
    thinking_budget_tokens.map_or(tier, |budget| {
        tier.max(budget.saturating_add(REASONING_OUTPUT_RESERVE_TOKENS))
    })
}
