//! Helpers for the per-response output cap (`model.max_tokens`), the `🟢 Live` setting that
//! switches between the transport's adaptive output-ceiling manager and a manual override.

/// `auto` is how an unset (or `0`) per-response output cap is shown and accepted.
pub const OUTPUT_MAX_TOKENS_AUTO: &str = "auto";

/// Display/normalized form of `model.max_tokens`: a positive integer, or `auto`.
pub fn output_max_tokens_label(value: Option<u32>) -> String {
    value
        .filter(|n| *n > 0)
        .map_or_else(|| OUTPUT_MAX_TOKENS_AUTO.to_owned(), |n| n.to_string())
}

/// Parses a user-supplied `model.max_tokens`: `auto` / `0` restores the adaptive mode,
/// any other positive integer pins the cap.
pub fn parse_output_max_tokens(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "auto" | "0") || trimmed == "自动" {
        return Some(OUTPUT_MAX_TOKENS_AUTO.to_owned());
    }
    trimmed
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .map(|n| n.to_string())
}

/// Value the settings console puts in place when the cap is toggled on from `auto`.
pub const OUTPUT_MAX_TOKENS_TOGGLE_DEFAULT: &str = "32768";
