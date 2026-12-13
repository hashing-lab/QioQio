//! Domain-agnostic reasoning pacing copy constants and bounded formatters (PR-3).
//!
//! Copy discipline (§2.6):
//! - Crisp English matching `static_system_prefix`.
//! - Fixed structure: `[Label] observed -> one next-step directive -> one delegation directive`.
//! - Every single block `<= 240` chars; merged single tail block `<= 600` chars; `<= 1` negation
//!   sentence per block; zero domain-specific terms.
//! - L1 soft pacing reports ONLY character/token volume vs budget (never elapsed seconds, per
//!   §2.2, so upstream gateway latency is never misattributed to model verbosity).
//! - Supports optional delegation overrides sourced from active skill frontmatter
//!   (`prohibitions.on_reasoning_guard`).

/// Maximum Unicode scalar length for any single rendered pacing block (§2.6).
pub const MAX_SINGLE_BLOCK_CHARS: usize = 240;

/// Maximum Unicode scalar length for a merged single tail block (e.g. Cold + L1, §2.4 / §2.6).
pub const MAX_MERGED_TAIL_CHARS: usize = 600;

/// Label for the `step == 0` cold-start anchor block.
pub const COLD_ANCHOR_LABEL: &str = "Cold Start";

/// Next-step directive for the cold-start anchor block.
pub const COLD_ANCHOR_NEXT_STEP: &str =
    "Pick the highest-priority unknown and issue the first concrete tool call now.";

/// Delegation directive for the cold-start anchor block (1 negation sentence).
pub const COLD_ANCHOR_DELEGATION: &str =
    "Do not restate reference material above; verify via live tool output.";

/// Full rendered cold-start anchor copy (`step == 0`, TTL = 1).
pub const COLD_ANCHOR_COPY: &str = "[Cold Start] step=0 -> Pick the highest-priority unknown and issue the first concrete tool call now. Do not restate reference material above; verify via live tool output.";

/// Label for L1 soft-watermark pacing directives.
pub const L1_SOFT_LABEL: &str = "Reasoning Pacing";

/// Next-step directive for L1 soft-watermark pacing.
pub const L1_SOFT_NEXT_STEP: &str = "Emit the next concrete tool call within 3 short lines.";

/// Default delegation directive for L1 soft-watermark pacing.
pub const L1_SOFT_DELEGATION: &str = "Offload enumeration and computation to fast tool execution.";

/// Label for L2 post-salvage execution discipline directives.
pub const L2_SALVAGE_LABEL: &str = "Execution Discipline";

/// Next-step directive for L2 post-salvage directives.
pub const L2_SALVAGE_NEXT_STEP: &str = "Keep reasoning brief and emit a concrete tool call now.";

/// Default delegation directive for L2 post-salvage directives.
pub const L2_SALVAGE_DELEGATION: &str = "Offload repetitive math or search to executable tools.";

/// Label for L3 repeated-salvage strict execution discipline directives.
pub const L3_STRICT_LABEL: &str = "STRICT EXECUTION DISCIPLINE";

/// Next-step directive for L3 strict directives.
pub const L3_STRICT_NEXT_STEP: &str = "Keep thought <= 3 lines and call a tool now.";

/// Default delegation directive for L3 strict directives (1 negation sentence).
pub const L3_STRICT_DELEGATION: &str =
    "Do not simulate in thought; run a script or tool directly.";

/// Exhaustive registry of all pacing copy constants audited by unit tests for length (`<= 240`),
/// negation budget (`<= 1`), and zero domain-specific vocabulary (§2.6).
pub const ALL_PACING_COPY_CONSTANTS: &[(&str, &str)] = &[
    ("COLD_ANCHOR_LABEL", COLD_ANCHOR_LABEL),
    ("COLD_ANCHOR_NEXT_STEP", COLD_ANCHOR_NEXT_STEP),
    ("COLD_ANCHOR_DELEGATION", COLD_ANCHOR_DELEGATION),
    ("COLD_ANCHOR_COPY", COLD_ANCHOR_COPY),
    ("L1_SOFT_LABEL", L1_SOFT_LABEL),
    ("L1_SOFT_NEXT_STEP", L1_SOFT_NEXT_STEP),
    ("L1_SOFT_DELEGATION", L1_SOFT_DELEGATION),
    ("L2_SALVAGE_LABEL", L2_SALVAGE_LABEL),
    ("L2_SALVAGE_NEXT_STEP", L2_SALVAGE_NEXT_STEP),
    ("L2_SALVAGE_DELEGATION", L2_SALVAGE_DELEGATION),
    ("L3_STRICT_LABEL", L3_STRICT_LABEL),
    ("L3_STRICT_NEXT_STEP", L3_STRICT_NEXT_STEP),
    ("L3_STRICT_DELEGATION", L3_STRICT_DELEGATION),
];

/// Truncates `raw` cleanly at a Unicode scalar boundary so it never exceeds `max_chars`.
fn clamp_chars(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = raw.chars().count();
    if count <= max_chars {
        return raw.to_owned();
    }
    if max_chars <= 3 {
        return raw.chars().take(max_chars).collect();
    }
    let prefix: String = raw.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

/// Formats `[Label] observed -> next_step delegation` strictly within [`MAX_SINGLE_BLOCK_CHARS`].
fn format_bounded_block(
    label: &str,
    observed: &str,
    next_step: &str,
    default_delegation: &str,
    custom_prohibition: Option<&str>,
) -> String {
    let delegation = custom_prohibition
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_delegation);
    let prefix = format!("[{label}] {observed} -> {next_step}");
    let full = format!("{prefix} {delegation}");
    if full.chars().count() <= MAX_SINGLE_BLOCK_CHARS {
        return full;
    }
    let prefix_chars = prefix.chars().count();
    if prefix_chars + 4 >= MAX_SINGLE_BLOCK_CHARS {
        return clamp_chars(&full, MAX_SINGLE_BLOCK_CHARS);
    }
    let rem = MAX_SINGLE_BLOCK_CHARS - prefix_chars - 1;
    format!("{prefix} {}", clamp_chars(delegation, rem))
}

/// Renders the `step == 0` cold-start anchor block (`<= 240` chars).
pub fn format_cold_anchor() -> String {
    COLD_ANCHOR_COPY.to_owned()
}

/// Renders an L1 soft-watermark pacing block reporting ONLY character count vs budget (never
/// elapsed seconds, per §2.2), bounded to `<= 240` chars.
pub fn format_l1_soft_pacing(
    chars: usize,
    budget_chars: usize,
    turns_left: u32,
    custom_prohibition: Option<&str>,
) -> String {
    format_l1_soft_pacing_with_unit(chars, budget_chars, "chars", turns_left, custom_prohibition)
}

/// Renders an L1 soft-watermark pacing block for an explicit volume unit (`"chars"` or
/// `"est_tokens"`), never mentioning elapsed seconds and bounded to `<= 240` chars.
pub fn format_l1_soft_pacing_with_unit(
    observed: usize,
    budget: usize,
    unit_label: &str,
    turns_left: u32,
    custom_prohibition: Option<&str>,
) -> String {
    let observed_text = format!("last={observed}/{budget} {unit_label} ({turns_left} turns left)");
    format_bounded_block(
        L1_SOFT_LABEL,
        &observed_text,
        L1_SOFT_NEXT_STEP,
        L1_SOFT_DELEGATION,
        custom_prohibition,
    )
}

/// Renders an L2 post-salvage execution discipline block bounded to `<= 240` chars.
pub fn format_l2_salvage(
    trigger: &str,
    chars: Option<usize>,
    budget_chars: usize,
    turns_left: u32,
    custom_prohibition: Option<&str>,
) -> String {
    let observed_text = match chars {
        Some(c) if budget_chars > 0 => {
            format!("{trigger} {c}/{budget_chars} chars ({turns_left} turns left)")
        }
        Some(c) => format!("{trigger} {c} chars ({turns_left} turns left)"),
        None => format!("{trigger} ({turns_left} turns left)"),
    };
    format_bounded_block(
        L2_SALVAGE_LABEL,
        &observed_text,
        L2_SALVAGE_NEXT_STEP,
        L2_SALVAGE_DELEGATION,
        custom_prohibition,
    )
}

/// Renders an L3 repeated-salvage strict execution discipline block bounded to `<= 240` chars.
pub fn format_l3_strict(
    salvage_count: u64,
    trigger: &str,
    chars: Option<usize>,
    budget_chars: usize,
    turns_left: u32,
    custom_prohibition: Option<&str>,
) -> String {
    let observed_text = match chars {
        Some(c) if budget_chars > 0 => {
            format!("#{salvage_count} {trigger} {c}/{budget_chars} chars ({turns_left} turns left)")
        }
        Some(c) => format!("#{salvage_count} {trigger} {c} chars ({turns_left} turns left)"),
        None => format!("#{salvage_count} {trigger} ({turns_left} turns left)"),
    };
    format_bounded_block(
        L3_STRICT_LABEL,
        &observed_text,
        L3_STRICT_NEXT_STEP,
        L3_STRICT_DELEGATION,
        custom_prohibition,
    )
}

/// Coalesces an optional `step == 0` Cold anchor and an optional inherited L1 (or higher) pacing
/// directive into ONE single tail block with Cold text FIRST and total length `<= 600` chars
/// (§2.4 / §2.6).
pub fn coalesce_cold_and_l1(cold: Option<&str>, l1: Option<&str>) -> Option<String> {
    let cold_clean = cold.map(str::trim).filter(|s| !s.is_empty());
    let l1_clean = l1.map(str::trim).filter(|s| !s.is_empty());
    match (cold_clean, l1_clean) {
        (None, None) => None,
        (Some(c), None) => Some(clamp_chars(c, MAX_MERGED_TAIL_CHARS)),
        (None, Some(l)) => Some(clamp_chars(l, MAX_MERGED_TAIL_CHARS)),
        (Some(c), Some(l)) => {
            let merged = format!("{c}\n{l}");
            if merged.chars().count() <= MAX_MERGED_TAIL_CHARS {
                Some(merged)
            } else {
                let c_bounded = clamp_chars(c, MAX_SINGLE_BLOCK_CHARS.min(MAX_MERGED_TAIL_CHARS));
                let used = c_bounded.chars().count();
                let rem = MAX_MERGED_TAIL_CHARS.saturating_sub(used + 1);
                if rem == 0 {
                    Some(c_bounded)
                } else {
                    Some(format!("{c_bounded}\n{}", clamp_chars(l, rem)))
                }
            }
        }
    }
}
