//! Claude Code-style `/cost` session token & estimated USD spend breakdown.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::Result;
use qioqio_core::{EventEnvelope, EventLog, EventPayload, TokenUsage};

/// Per-million-token USD pricing rates `(input, output, cache_read, cache_write)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelPricing {
    pub input_per_m: f64,
    pub output_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: f64,
    pub known: bool,
}

/// Looks up approximate list USD/1M-token pricing by model identifier prefix/substring.
pub fn pricing_for_model(model: &str) -> ModelPricing {
    let m = model.to_ascii_lowercase();
    if m.contains("opus") {
        ModelPricing { input_per_m: 15.0, output_per_m: 75.0, cache_read_per_m: 1.5, cache_write_per_m: 18.75, known: true }
    } else if m.contains("sonnet") {
        ModelPricing { input_per_m: 3.0, output_per_m: 15.0, cache_read_per_m: 0.3, cache_write_per_m: 3.75, known: true }
    } else if m.contains("haiku") {
        ModelPricing { input_per_m: 0.8, output_per_m: 4.0, cache_read_per_m: 0.08, cache_write_per_m: 1.0, known: true }
    } else if m.contains("gpt-5") || m.contains("codex") {
        ModelPricing { input_per_m: 2.0, output_per_m: 8.0, cache_read_per_m: 0.5, cache_write_per_m: 2.0, known: true }
    } else if m.contains("o3-mini") || m.contains("o4-mini") || m.contains("gpt-4o-mini") {
        ModelPricing { input_per_m: 1.1, output_per_m: 4.4, cache_read_per_m: 0.275, cache_write_per_m: 1.1, known: true }
    } else if m.contains("o3") || m.contains("gpt-4o") {
        ModelPricing { input_per_m: 2.5, output_per_m: 10.0, cache_read_per_m: 1.25, cache_write_per_m: 2.5, known: true }
    } else if m.contains("gemini") && m.contains("flash") {
        ModelPricing { input_per_m: 0.3, output_per_m: 2.5, cache_read_per_m: 0.075, cache_write_per_m: 0.3, known: true }
    } else if m.contains("gemini") {
        ModelPricing { input_per_m: 1.25, output_per_m: 10.0, cache_read_per_m: 0.31, cache_write_per_m: 1.25, known: true }
    } else if m.contains("deepseek") {
        ModelPricing { input_per_m: 0.27, output_per_m: 1.1, cache_read_per_m: 0.07, cache_write_per_m: 0.27, known: true }
    } else if m.contains("glm") && m.contains("flash") {
        ModelPricing { input_per_m: 0.1, output_per_m: 0.1, cache_read_per_m: 0.02, cache_write_per_m: 0.1, known: true }
    } else if m.contains("glm") {
        ModelPricing { input_per_m: 0.6, output_per_m: 2.2, cache_read_per_m: 0.15, cache_write_per_m: 0.6, known: true }
    } else if m.contains("mock") || m.contains("ollama") || m.contains("local") {
        ModelPricing { input_per_m: 0.0, output_per_m: 0.0, cache_read_per_m: 0.0, cache_write_per_m: 0.0, known: true }
    } else {
        ModelPricing { input_per_m: 2.0, output_per_m: 8.0, cache_read_per_m: 0.4, cache_write_per_m: 2.5, known: false }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ModelCostBucket {
    pub turns: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_creation_tokens: u64,
    pub reasoning_tokens: u64,
    pub estimated_usd: f64,
    pub cache_savings_usd: f64,
    pub pricing_known: bool,
}

/// Aggregated session token & cost summary across the active event lineage.
#[derive(Clone, Debug, Default)]
pub struct SessionCostReport {
    pub total_turns: usize,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cached_tokens: u64,
    pub total_cache_creation_tokens: u64,
    pub total_reasoning_tokens: u64,
    pub total_usd: f64,
    pub total_cache_savings_usd: f64,
    pub by_model: BTreeMap<String, ModelCostBucket>,
}

fn add_usage(bucket: &mut ModelCostBucket, usage: TokenUsage, pricing: ModelPricing) {
    let uncached_in = usage.input_tokens.saturating_sub(usage.cached_tokens);
    let cost = (uncached_in as f64 * pricing.input_per_m
        + usage.cached_tokens as f64 * pricing.cache_read_per_m
        + usage.cache_creation_tokens as f64 * pricing.cache_write_per_m
        + usage.output_tokens as f64 * pricing.output_per_m)
        / 1_000_000.0;
    let savings = (usage.cached_tokens as f64 * (pricing.input_per_m - pricing.cache_read_per_m).max(0.0))
        / 1_000_000.0;

    bucket.turns += 1;
    bucket.input_tokens = bucket.input_tokens.saturating_add(usage.input_tokens);
    bucket.output_tokens = bucket.output_tokens.saturating_add(usage.output_tokens);
    bucket.cached_tokens = bucket.cached_tokens.saturating_add(usage.cached_tokens);
    bucket.cache_creation_tokens = bucket
        .cache_creation_tokens
        .saturating_add(usage.cache_creation_tokens);
    bucket.reasoning_tokens = bucket.reasoning_tokens.saturating_add(usage.reasoning_tokens);
    bucket.estimated_usd += cost;
    bucket.cache_savings_usd += savings;
    bucket.pricing_known = pricing.known;
}

/// Aggregates token usage and estimated USD cost from a lineage of events.
pub fn compute_session_cost(events: &[EventEnvelope]) -> SessionCostReport {
    let mut report = SessionCostReport::default();
    for ev in events {
        if let EventPayload::ModelResponse { model, usage, .. } = &ev.payload {
            let key = if model.trim().is_empty() {
                "unknown".to_owned()
            } else {
                model.clone()
            };
            let pricing = pricing_for_model(&key);
            let bucket = report.by_model.entry(key).or_default();
            add_usage(bucket, *usage, pricing);
        }
    }
    for b in report.by_model.values() {
        report.total_turns += b.turns;
        report.total_input_tokens = report.total_input_tokens.saturating_add(b.input_tokens);
        report.total_output_tokens = report.total_output_tokens.saturating_add(b.output_tokens);
        report.total_cached_tokens = report.total_cached_tokens.saturating_add(b.cached_tokens);
        report.total_cache_creation_tokens = report
            .total_cache_creation_tokens
            .saturating_add(b.cache_creation_tokens);
        report.total_reasoning_tokens = report
            .total_reasoning_tokens
            .saturating_add(b.reasoning_tokens);
        report.total_usd += b.estimated_usd;
        report.total_cache_savings_usd += b.cache_savings_usd;
    }
    report
}

fn fmt_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Formats a [`SessionCostReport`] for `/cost`.
pub fn format_cost_report(report: &SessionCostReport) -> String {
    if report.total_turns == 0 {
        return "Session Cost Summary:\n  Total cost:  $0.0000 (no model turns recorded yet)".to_owned();
    }
    let cache_pct = if report.total_input_tokens > 0 {
        (report.total_cached_tokens as f64 / report.total_input_tokens as f64) * 100.0
    } else {
        0.0
    };
    let mut out = format!("Session Cost Summary ({} model turns):\n", report.total_turns);
    let _ = writeln!(out, "  Total cost:     ${:.4} (estimated)", report.total_usd);
    let _ = writeln!(
        out,
        "  Input tokens:   {} ({} cached · {:.1}% hit, {} cache write)",
        fmt_commas(report.total_input_tokens),
        fmt_commas(report.total_cached_tokens),
        cache_pct,
        fmt_commas(report.total_cache_creation_tokens),
    );
    let _ = writeln!(
        out,
        "  Output tokens:  {}{}",
        fmt_commas(report.total_output_tokens),
        if report.total_reasoning_tokens > 0 {
            format!(" ({} reasoning)", fmt_commas(report.total_reasoning_tokens))
        } else {
            String::new()
        }
    );
    if report.total_cache_savings_usd > 0.00005 {
        let _ = writeln!(
            out,
            "  Cache savings:  ~${:.4} saved via KV prefix cache",
            report.total_cache_savings_usd
        );
    }
    let _ = writeln!(out, "\nBy model:");
    for (model, b) in &report.by_model {
        let approx = if b.pricing_known { "" } else { " [default rate]" };
        let _ = writeln!(
            out,
            "  - {model}: ${:.4}{approx} ({} turns · {} in / {} out / {} cached)",
            b.estimated_usd,
            b.turns,
            fmt_commas(b.input_tokens),
            fmt_commas(b.output_tokens),
            fmt_commas(b.cached_tokens),
        );
    }
    out.trim_end().to_owned()
}

/// Computes and formats `/cost` over the active lineage of `event_log`.
pub async fn format_cost_text(event_log: &dyn EventLog) -> Result<String> {
    let head = event_log.head().await?;
    let events = match &head {
        Some(hid) => event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    Ok(format_cost_report(&compute_session_cost(&events)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, ExecutorKind, FinishReason};

    #[test]
    fn computes_cost_and_cache_savings_across_models() {
        let events = vec![
            EventEnvelope::new(
                None,
                AgentId::from("worker"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "claude-sonnet-4-5".to_owned(),
                    content: "ok".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        input_tokens: 100_000,
                        output_tokens: 10_000,
                        cached_tokens: 80_000,
                        cache_creation_tokens: 0,
                        reasoning_tokens: 2_000,
                    },
                    finish_reason: FinishReason::Stop,
                    reasoning_content: None,
                    opaque_state: None,
                },
            ),
        ];
        let report = compute_session_cost(&events);
        assert_eq!(report.total_turns, 1);
        // 20k uncached * $3/M = $0.06, 80k cached * $0.3/M = $0.024, 10k out * $15/M = $0.15 => $0.234
        assert!((report.total_usd - 0.234).abs() < 1e-6, "got {}", report.total_usd);
        assert!(report.total_cache_savings_usd > 0.20);
        let text = format_cost_report(&report);
        assert!(text.contains("$0.2340"), "{text}");
        assert!(text.contains("80.0% hit"), "{text}");
        assert!(text.contains("claude-sonnet-4-5"), "{text}");
    }
}
