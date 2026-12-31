//! Dynamic runtime timeout scaling and per-knob overrides (`QIOQIO_TIMEOUT_SCALE`, etc.).
//!
//! Allows adapting probe, seed, synthesizer, LLM, and session wall-clock budgets at runtime
//! (e.g. during peak LLM provider latency) via environment variables with zero recompilation.

/// Environment variable scaling all internal timeout budgets (float in `0.25..=10.0`, default `1.0`).
pub const TIMEOUT_SCALE_ENV: &str = "QIOQIO_TIMEOUT_SCALE";
/// Optional exact override for per-probe wall timeout in seconds.
pub const PROBE_TIMEOUT_SECS_ENV: &str = "QIOQIO_PROBE_TIMEOUT_SECS";
/// Optional exact override for per-probe tool step budget (`0` = unlimited).
pub const PROBE_MAX_STEPS_ENV: &str = "QIOQIO_PROBE_MAX_STEPS";
/// Optional exact override for Wave 0 seed probe wall timeout in seconds.
pub const SEED_TIMEOUT_SECS_ENV: &str = "QIOQIO_SEED_TIMEOUT_SECS";
/// Optional exact override for stateless Synthesizer request timeout in seconds.
pub const SYNTH_TIMEOUT_SECS_ENV: &str = "QIOQIO_SYNTH_TIMEOUT_SECS";
/// Optional exact override for LLM handshake/stream-idle timeout in milliseconds.
pub const LLM_TIMEOUT_MS_ENV: &str = "QIOQIO_LLM_TIMEOUT_MS";
/// Optional exact override for overall session wall-clock budget in seconds.
pub const WALL_SECS_ENV: &str = "QIOQIO_WALL_SECS";
/// Toggle for `ReasoningPhaseGuardProvider` (`0|false|off|no` disables; default enabled).
pub const REASONING_PHASE_GUARD_ENV: &str = "QIOQIO_REASONING_PHASE_GUARD";
/// Optional exact override for probe-tier `PureReasoning` char soft cap (`0` = unbounded).
pub const PROBE_MAX_REASONING_CHARS_ENV: &str = "QIOQIO_PROBE_MAX_REASONING_CHARS";
/// Optional exact override for probe-tier `PureReasoning` elapsed-secs soft cap (`0` = unbounded).
pub const PROBE_MAX_REASONING_SECS_ENV: &str = "QIOQIO_PROBE_MAX_REASONING_SECS";
/// Optional exact override for focus-tier `PureReasoning` char soft cap (`0` = unbounded).
pub const FOCUS_MAX_REASONING_CHARS_ENV: &str = "QIOQIO_FOCUS_MAX_REASONING_CHARS";
/// Optional exact override for focus-tier `PureReasoning` elapsed-secs soft cap (`0` = unbounded).
pub const FOCUS_MAX_REASONING_SECS_ENV: &str = "QIOQIO_FOCUS_MAX_REASONING_SECS";
/// Optional provider-level minimum `ReasoningEffort` floor (`low|medium|high|max`).
pub const MIN_REASONING_EFFORT_ENV: &str = "QIOQIO_MIN_REASONING_EFFORT";

fn parse_scale(raw: Option<&str>) -> f64 {
    raw.and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.clamp(0.25, 10.0))
        .unwrap_or(1.0)
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
}

fn env_usize_allow_zero(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
}

/// Active runtime timeout multiplier from `QIOQIO_TIMEOUT_SCALE` (clamped `0.25..=10.0`).
pub(crate) fn timeout_scale() -> f64 {
    let raw = std::env::var(TIMEOUT_SCALE_ENV).ok();
    parse_scale(raw.as_deref())
}

/// Scales a positive duration value by `scale`, preserving a sensible floor (`min_val`).
pub(crate) fn scale_u64(base: u64, scale: f64, min_val: u64) -> u64 {
    let scaled = ((base as f64) * scale).round();
    if !scaled.is_finite() || scaled <= 0.0 {
        min_val
    } else {
        (scaled as u64).max(min_val)
    }
}

pub(crate) fn effective_probe_timeout_secs(profile_secs: u64) -> u64 {
    if let Some(exact) = env_u64(PROBE_TIMEOUT_SECS_ENV) {
        return exact.max(15);
    }
    scale_u64(profile_secs.max(5), timeout_scale(), 15)
}

/// Resolves effective per-probe tool step cap; `0` denotes unlimited steps (bounded only by
/// wall-clock soft wrap-up and outer session budgets).
pub(crate) fn effective_probe_max_steps(profile_steps: usize) -> usize {
    env_usize_allow_zero(PROBE_MAX_STEPS_ENV).unwrap_or(profile_steps)
}

pub(crate) fn effective_seed_timeout_secs(base_secs: u64) -> u64 {
    if let Some(exact) = env_u64(SEED_TIMEOUT_SECS_ENV) {
        return exact.max(30);
    }
    scale_u64(base_secs.max(30), timeout_scale(), 30)
}

pub(crate) fn effective_synth_timeout_ms(base_ms: u64) -> u64 {
    if let Some(exact_secs) = env_u64(SYNTH_TIMEOUT_SECS_ENV) {
        return exact_secs.saturating_mul(1_000).max(15_000);
    }
    scale_u64(base_ms.max(15_000), timeout_scale(), 15_000)
}

pub(crate) fn effective_llm_timeout_ms(base_ms: u64) -> u64 {
    if let Some(exact_ms) = env_u64(LLM_TIMEOUT_MS_ENV) {
        return exact_ms.max(5_000);
    }
    scale_u64(base_ms.max(5_000), timeout_scale(), 5_000)
}

pub(crate) fn effective_wall_secs_override() -> Option<u64> {
    env_u64(WALL_SECS_ENV)
}

fn env_u64_allow_zero(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Resolves runtime `ReasoningPhaseGuardConfig` with `QIOQIO_TIMEOUT_SCALE` applied to
/// elapsed-second limits and optional per-knob environment overrides.
pub(crate) fn effective_reasoning_phase_guard_config() -> qioqio_llm::ReasoningPhaseGuardConfig {
    let mut cfg = qioqio_llm::ReasoningPhaseGuardConfig::default();
    if let Ok(raw) = std::env::var(REASONING_PHASE_GUARD_ENV)
        && matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    {
        cfg.enabled = false;
        return cfg;
    }
    let scale = timeout_scale();
    cfg.probe.max_reasoning_secs = env_u64_allow_zero(PROBE_MAX_REASONING_SECS_ENV)
        .unwrap_or_else(|| scale_u64(cfg.probe.max_reasoning_secs, scale, 15));
    cfg.focus.max_reasoning_secs = env_u64_allow_zero(FOCUS_MAX_REASONING_SECS_ENV)
        .unwrap_or_else(|| scale_u64(cfg.focus.max_reasoning_secs, scale, 30));
    cfg.wrapup.max_reasoning_secs = scale_u64(cfg.wrapup.max_reasoning_secs, scale, 15);
    if let Some(chars) = env_usize_allow_zero(PROBE_MAX_REASONING_CHARS_ENV) {
        cfg.probe.max_reasoning_chars = chars;
    }
    if let Some(chars) = env_usize_allow_zero(FOCUS_MAX_REASONING_CHARS_ENV) {
        cfg.focus.max_reasoning_chars = chars;
    }
    cfg
}

/// Resolves interactive-session `ReasoningPhaseGuardConfig`: keeps healthy reasoning unbounded
/// unless explicitly overridden via environment variables or profile `model_overrides`, while
/// enabling structural repetition & 4-gram novelty-collapse salvage by default.
pub(crate) fn effective_interactive_reasoning_phase_guard_config()
-> qioqio_llm::ReasoningPhaseGuardConfig {
    let mut cfg = qioqio_llm::ReasoningPhaseGuardConfig::lightweight_repetition_guard();
    if let Ok(raw) = std::env::var(REASONING_PHASE_GUARD_ENV)
        && matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    {
        cfg.enabled = false;
        return cfg;
    }
    if let Some(secs) = env_u64_allow_zero(PROBE_MAX_REASONING_SECS_ENV) {
        cfg.probe.max_reasoning_secs = secs;
    }
    if let Some(secs) = env_u64_allow_zero(FOCUS_MAX_REASONING_SECS_ENV) {
        cfg.focus.max_reasoning_secs = secs;
    }
    if let Some(chars) = env_usize_allow_zero(PROBE_MAX_REASONING_CHARS_ENV) {
        cfg.probe.max_reasoning_chars = chars;
    }
    if let Some(chars) = env_usize_allow_zero(FOCUS_MAX_REASONING_CHARS_ENV) {
        cfg.focus.max_reasoning_chars = chars;
    }
    cfg
}

/// Resolves an optional provider-level minimum `ReasoningEffort` floor from
/// `QIOQIO_MIN_REASONING_EFFORT` (`low|medium|high|max`).
pub(crate) fn parse_min_reasoning_effort(raw: Option<&str>) -> Option<qioqio_core::ReasoningEffort> {
    let val = raw?.trim().to_ascii_lowercase();
    match val.as_str() {
        "zero" | "none" => Some(qioqio_core::ReasoningEffort::Zero),
        "minimal" => Some(qioqio_core::ReasoningEffort::Minimal),
        "low" => Some(qioqio_core::ReasoningEffort::Low),
        "medium" => Some(qioqio_core::ReasoningEffort::Medium),
        "high" => Some(qioqio_core::ReasoningEffort::High),
        "max" => Some(qioqio_core::ReasoningEffort::Max),
        _ => None,
    }
}

pub(crate) fn effective_min_reasoning_effort() -> Option<qioqio_core::ReasoningEffort> {
    let raw = std::env::var(MIN_REASONING_EFFORT_ENV).ok();
    parse_min_reasoning_effort(raw.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scale_clamps_and_defaults() {
        assert!((parse_scale(None) - 1.0).abs() < 1e-9);
        assert!((parse_scale(Some("invalid")) - 1.0).abs() < 1e-9);
        assert!((parse_scale(Some("-2")) - 1.0).abs() < 1e-9);
        assert!((parse_scale(Some("0.05")) - 0.25).abs() < 1e-9);
        assert!((parse_scale(Some("2.5")) - 2.5).abs() < 1e-9);
        assert!((parse_scale(Some("99")) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn scale_u64_scales_and_respects_floor() {
        assert_eq!(scale_u64(180, 2.0, 15), 360);
        assert_eq!(scale_u64(180, 1.5, 15), 270);
        assert_eq!(scale_u64(10, 0.25, 15), 15);
    }
}
