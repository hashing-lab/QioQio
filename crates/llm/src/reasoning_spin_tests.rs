use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStream,
    LlmStreamChunk, ReasoningEffort, TokenUsage, ToolCallSpec, ToolSpec,
};
use serde_json::json;
use tokio::sync::mpsc;

use super::*;
use crate::PrefixStabilityGuard;
use crate::reasoning_guard::{
    ReasoningCallHook, ReasoningEndedBy, ReasoningGuardTier, ReasoningPhaseGuardConfig,
    ReasoningPhaseGuardProvider, ReasoningPhaseLimits, SalvageTrigger, scope_reasoning_call_hook,
    scope_reasoning_guard_tier,
};
use crate::reasoning_repetition::RepetitionDetectorConfig;

struct ScriptedSpinProvider {
    calls: Mutex<Vec<LlmRequest>>,
    scripts: Mutex<VecDeque<Vec<LlmStreamChunk>>>,
}

impl ScriptedSpinProvider {
    fn new(scripts: Vec<Vec<LlmStreamChunk>>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            scripts: Mutex::new(scripts.into()),
        }
    }

    fn recorded_calls(&self) -> Vec<LlmRequest> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedSpinProvider {
    fn provider_id(&self) -> &str {
        "scripted-spin"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        unreachable!("spin tests exercise stream()")
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        self.calls.lock().unwrap().push(request);
        let chunks = self.scripts.lock().unwrap().pop_front().unwrap_or_default();
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            for chunk in chunks {
                if tx.send(Ok(chunk)).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

fn tool_done_chunk(call_id: &str, cmd: &str) -> Vec<LlmStreamChunk> {
    let tc = ToolCallSpec {
        call_id: call_id.to_owned().into(),
        name: "run_tool".to_owned(),
        arguments: json!({ "cmd": cmd }),
        opaque_state: None,
    };
    vec![
        LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: Some(call_id.to_owned()),
            name: Some("run_tool".to_owned()),
            arguments_delta: format!(r#"{{"cmd":"{cmd}"}}"#),
        },
        LlmStreamChunk::Done(LlmResponse {
            content: String::new(),
            reasoning_content: None,
            tool_calls: vec![tc],
            usage: TokenUsage::default(),
            model: "test-model".to_owned(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        }),
    ]
}

fn sample_request_with_context(user_text: &str) -> LlmRequest {
    LlmRequest {
        model: "test-model".to_owned(),
        static_system_prefix: "FROZEN_PREFIX_SPIN_V1".to_owned(),
        messages: vec![ChatMessage::user(user_text)],
        tools: vec![ToolSpec::new(
            "run_tool",
            "Execute a local command",
            Default::default(),
        )],
        visible_tool_mask: None,
        reasoning_effort: Some(ReasoningEffort::Medium),
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

/// Generates ~3.8k chars of high-density hex/math simulation with unique lines and zero
/// repeated 28-char substrings, plus a head marker and a tail script draft near char 3,450.
fn build_non_repeating_math_stream() -> Vec<String> {
    let mut chunks = Vec::new();
    chunks.push(
        "HEAD_OPENING_MARKER: compute initial values before running helper.\n".to_owned(),
    );
    let mut total = chunks[0].chars().count();
    let ops = ['^', '+', '-', '*', '|', '&'];
    let mut seed: u64 = 0x1357_9bdf_2468_ace1;
    let mut idx = 0usize;
    while total < 3_420 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let a = ((seed >> 16) & 0xffff) as u32 | 0x1000;
        let b = ((seed >> 32) & 0xffff) as u32 | 0x0100;
        let c = ((seed >> 48) & 0x0fff) as u32 + 17;
        let op1 = ops[idx % ops.len()];
        let op2 = ops[(idx + 2) % ops.len()];
        let res = (a ^ b).wrapping_add(c);
        let line = match idx % 3 {
            0 => format!("0x{a:04x} {op1} 0x{b:04x} = 0x{res:04x}; ({c} << 2) % 997 = {}\n", (c << 2) % 997),
            1 => format!("({a} {op2} {b}) + 0x{c:03x} -> 0x{res:04x} & 0x7fff = 0x{:04x}\n", res & 0x7fff),
            _ => format!("0x{res:04x} >> 3 | 0x{a:04x} = 0x{:04x}; {b} % {c} = {}\n", (res >> 3) | a, b % c),
        };
        total += line.chars().count();
        chunks.push(line);
        idx += 1;
    }
    chunks.push(
        "TAIL_SCRIPT_DRAFT: python3 -c \"print(hex(0x4a2f ^ 0x19e3 + 41))\"\n".to_owned(),
    );
    chunks.push("0x9182 + 0x3746 - 0x1122 = 0xb7a6; 4096 / 17 = 240\n".repeat(4));
    chunks
}

/// Generates ~4.2k chars of genuinely varied English prose rich in `a-f` letters with zero
/// digits, zero math operators, and high 4-gram novelty.
fn build_hex_letter_english_prose() -> String {
    let hex_words = [
        "cafe", "facade", "faded", "beef", "deaf", "feedback", "decade", "bead", "cab", "face",
        "badge", "dead", "feed", "decaf", "ceded", "added", "bedded", "effaced", "defaced",
        "cabbage", "cedar", "fable", "fabric", "baffle", "dabble", "abide", "accede", "decade",
    ];
    let adjectives = [
        "quiet", "bright", "calm", "crisp", "warm", "gentle", "soft", "clear", "fresh", "aged",
        "pale", "broad", "neat", "bold", "sweet", "smooth", "swift", "light", "plain", "grand",
        "vivid", "clean", "brisk", "steady", "subtle", "dense", "open", "deep", "round", "sharp",
        "keen", "spare", "lush", "rich", "pure", "fair", "fine", "tall", "wide", "short",
        "prime", "noble", "modest", "silent", "humble", "modern", "classic", "rustic", "coastal",
        "alpine", "meadow", "forest", "harbor", "valley", "desert", "island",
    ];
    let verbs = [
        "outlined", "reviewed", "gathered", "prepared", "sketched", "arranged", "examined",
        "recorded", "compared", "observed", "polished", "restored", "measured", "verified",
        "selected", "balanced", "inspired", "captured", "composed", "narrated", "endorsed",
        "anchored", "filtered", "archived", "rendered", "adjusted", "refined", "mapped",
    ];
    let places = [
        "gallery", "courtyard", "library", "workshop", "veranda", "terrace", "pavilion",
        "conservatory", "studio", "atrium", "hallway", "balcony", "orchard", "botanical",
        "riverside", "hillside", "promenade", "overlook", "corridor", "rotunda", "alcove",
        "sanctuary", "observatory", "bookshop", "bakery", "market", "harborfront", "plaza",
    ];
    let mut out = String::new();
    for i in 0..56 {
        let h1 = hex_words[i % hex_words.len()];
        let h2 = hex_words[(i * 5 + 3) % hex_words.len()];
        let h3 = hex_words[(i * 7 + 11) % hex_words.len()];
        let adj1 = adjectives[i];
        let adj2 = adjectives[(i * 3 + 17) % adjectives.len()];
        let verb = verbs[i % verbs.len()];
        let place = places[(i * 2 + 5) % places.len()];
        let tail_tag = adjectives[(i * 11 + 23) % adjectives.len()];
        out.push_str(&format!(
            "A {adj1} {h1} visitor inside the {adj2} {place} {verb} {h2} notes and {h3} craft during a {tail_tag} afternoon.\n"
        ));
    }
    out
}

/// Generates ~4.0k chars of pure-prose circling by shuffling paraphrased clauses (zero digits,
/// per-sentence chunks) with explicit head and tail anchors inside the pre-salvage window.
fn build_low_novelty_circling_chunks() -> Vec<String> {
    let base_clauses = [
        "We should inspect the configuration loader before opening any network listener",
        "The parser validates incoming header fields against the expected schema layout",
        "Next verify whether the worker queue drains cleanly during graceful shutdown",
        "Compare the serialization format across storage layers to confirm exact parity",
        "Trace the retry scheduler backoff interval whenever upstream responses stall",
        "Check the cache eviction sequence as buffered entries approach the memory ceiling",
        "Review structured logging filters so sensitive tokens stay redacted everywhere",
        "Confirm deterministic ordering for merged summary records after worker completion",
    ];
    let lead_ins = ["First,", "Also,", "Then,", "Still,", "Again,", "Next,", "Now,", "Meanwhile,"];
    let mut chunks = vec![
        "HEAD_OPENING_ANCHOR: outline the primary subsystems before inspecting runtime state.\n"
            .to_owned(),
    ];
    let mut total = chunks[0].chars().count();
    let mut step = 0usize;
    while total < 3_340 {
        let clause_idx = (step * 3 + (step / base_clauses.len()) * 5) % base_clauses.len();
        let lead = lead_ins[step % lead_ins.len()];
        let line = format!("{lead} {}.\n", base_clauses[clause_idx]);
        total += line.chars().count();
        chunks.push(line);
        step += 1;
    }
    chunks.push(
        "TAIL_LATEST_ANCHOR: verify whether the worker queue drains cleanly during graceful shutdown.\n"
            .to_owned(),
    );
    for extra in 0..6 {
        let clause_idx = (extra * 3 + 1) % base_clauses.len();
        let lead = lead_ins[(step + extra) % lead_ins.len()];
        chunks.push(format!("{lead} {}.\n", base_clauses[clause_idx]));
    }
    chunks
}

#[test]
fn default_config_is_off_and_zero_behavior() {
    let cfg = SpinDetectorConfig::default();
    assert_eq!(cfg.mode, SpinDetectorMode::Off);
    assert!(!cfg.is_active());
    assert_eq!(cfg.warmup_chars, DEFAULT_SPIN_WARMUP_CHARS);
    assert_eq!(cfg.window_chars, DEFAULT_SPIN_WINDOW_CHARS);
    assert_eq!(cfg.consecutive_windows, DEFAULT_SPIN_CONSECUTIVE_WINDOWS);

    let msgs = vec![ChatMessage::user("context sentence one two three four five six")];
    let mut det = ReasoningSpinDetector::new(cfg, &msgs);
    assert!(!det.is_active());
    assert_eq!(det.push(&"0x1234 + 0x5678 = 0x68ac\n".repeat(200)), None);
    assert_eq!(det.observation(), SpinObservation::default());
    assert_eq!(det.tripped(), None);
    assert_eq!(det.effective_cap_chars(10_000), None);
    assert!(!det.enforce_exceeded(10_000, 50_000));
}

#[test]
fn effective_cap_formula_respects_floor_hard_cap_and_shrink_factor() {
    let cfg = SpinDetectorConfig::default(); // min_cap=3500, shrink=0.6
    // Normal shrink: 16000 * (1 - 0.6 * 1.0) = 6400
    assert_eq!(cfg.effective_cap_chars(16_000, 1.0), 6_400);
    // Floor kicks in: 6000 * (1 - 0.6 * 1.0) = 2400 -> clamped up to min_cap_chars = 3500
    assert_eq!(cfg.effective_cap_chars(6_000, 1.0), 3_500);
    // Never relaxes above a tighter hard_cap: hard_cap=2000 < min_cap=3500 -> stays 2000
    assert_eq!(cfg.effective_cap_chars(2_000, 1.0), 2_000);
    // Zero spin_score preserves hard_cap
    assert_eq!(cfg.effective_cap_chars(16_000, 0.0), 16_000);
    // Unbounded hard_cap (0) falls back to min_cap_chars
    assert_eq!(cfg.effective_cap_chars(0, 0.8), 3_500);
}

#[test]
fn hex_letter_english_prose_does_not_false_positive_on_s2_density() {
    // Plain English words composed of letters a-f must NOT be misclassified as hex.
    for word in [
        "cafe", "facade", "faded", "beef", "deaf", "feedback", "decade", "bead", "deadbeef",
        "handler_v2", "sha256", "base64", "utf8", "0x", "0xnothex",
    ] {
        assert!(
            !is_numeric_or_hex_token(word),
            "plain/identifier token `{word}` must not count as numeric/hex"
        );
    }
    for num in [
        "0", "42", "1_000", "0xdeadbeef", "0XCAFE", "0x1a3f", "3f8a9c", "0b10110", "0o755",
    ] {
        assert!(
            is_numeric_or_hex_token(num),
            "numeric/hex token `{num}` must be counted"
        );
    }

    let prose = build_hex_letter_english_prose();
    assert!(prose.chars().count() > 4_000);
    assert_eq!(compute_symbolic_density("cafe facade faded beef deaf feedback"), 0.0);

    let cfg = SpinDetectorConfig {
        mode: SpinDetectorMode::Enforce,
        ..SpinDetectorConfig::default()
    };
    let mut det = ReasoningSpinDetector::new(cfg, &[]);
    assert_eq!(det.push(&prose), None);
    let obs = det.observation();
    assert!(
        obs.s2_density < 0.05,
        "a-f heavy English prose must have near-zero s2_density, got {}",
        obs.s2_density
    );
    assert_eq!(obs.spin_score, 0.0);
    assert_eq!(det.tripped(), None);
}

#[test]
fn chunk_boundary_invariance_matches_single_char_and_whole_buffer() {
    let full: String = build_non_repeating_math_stream().concat();
    let cfg = SpinDetectorConfig {
        mode: SpinDetectorMode::Enforce,
        ..SpinDetectorConfig::default()
    };

    let mut whole = ReasoningSpinDetector::new(cfg, &[]);
    let t_whole = whole.push(&full);

    let mut single_char = ReasoningSpinDetector::new(cfg, &[]);
    let mut buf = [0u8; 4];
    for ch in full.chars() {
        let _ = single_char.push(ch.encode_utf8(&mut buf));
    }

    let mut chunked_37 = ReasoningSpinDetector::new(cfg, &[]);
    let chars: Vec<char> = full.chars().collect();
    for piece in chars.chunks(37) {
        let s: String = piece.iter().collect();
        let _ = chunked_37.push(&s);
    }

    assert_eq!(t_whole, Some(SpinSignalKind::SymbolicDensity));
    assert_eq!(whole.tripped(), single_char.tripped());
    assert_eq!(whole.tripped(), chunked_37.tripped());
    assert_eq!(whole.observation(), single_char.observation());
    assert_eq!(whole.observation(), chunked_37.observation());
}

#[test]
fn cjk_context_echo_and_utf8_tail_slicing_are_safe() {
    let cjk_sentence = "系统加载配置文件并校验全部字段签名后再启动本地监听服务。";
    let context_msg = cjk_sentence.repeat(200); // > 8 KiB UTF-8
    let cfg = SpinDetectorConfig {
        mode: SpinDetectorMode::Shadow,
        warmup_chars: 1_000,
        window_chars: 256,
        consecutive_windows: 2,
        ..SpinDetectorConfig::default()
    };
    let mut det = ReasoningSpinDetector::new(cfg, &[ChatMessage::user(context_msg)]);
    let echo_stream = cjk_sentence.repeat(50);
    let tripped = det.push(&echo_stream);
    assert_eq!(tripped, Some(SpinSignalKind::ContextEcho));
    assert!(det.observation().s1_echo >= cfg.context_echo_max);
    assert!(det.observation().spin_score >= 0.5);
}

#[tokio::test]
async fn symbolic_density_stream_salvages_tail_only_in_enforce_and_records_only_in_shadow() {
    let math_chunks = build_non_repeating_math_stream();
    let full_text: String = math_chunks.concat();
    let total_chars = full_text.chars().count();
    assert!((3_500..=4_200).contains(&total_chars), "got {total_chars}");

    // Confirm there is NO long exact repeated substring in the math stream body.
    let body_lines: Vec<&str> = full_text.lines().skip(1).take(50).collect();
    let unique_lines: HashSet<&str> = body_lines.iter().copied().collect();
    assert_eq!(
        unique_lines.len(),
        body_lines.len(),
        "every simulation line must be distinct (no exact repeated substring)"
    );

    let make_primary = || {
        let mut seq: Vec<LlmStreamChunk> = math_chunks
            .iter()
            .cloned()
            .map(LlmStreamChunk::ReasoningDelta)
            .collect();
        seq.extend(tool_done_chunk("call_primary", "normal_step"));
        seq
    };

    // 1. Enforce mode: early salvage with tail-only excerpt, zero prefix drift.
    let inner_enforce = Arc::new(ScriptedSpinProvider::new(vec![
        make_primary(),
        tool_done_chunk("call_salvage_s2", "run_script"),
    ]));
    let prefix_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&inner_enforce) as Arc<dyn LlmProvider>
    ));
    let guard_enforce = ReasoningPhaseGuardProvider::new(
        Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 6_500,
                max_reasoning_secs: 60,
            },
            salvage_head_chars: 180,
            salvage_tail_chars: 260,
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig {
                mode: SpinDetectorMode::Enforce,
                ..SpinDetectorConfig::default()
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook_enforce = Arc::new(ReasoningCallHook::default());
    let mut s_enforce = scope_reasoning_call_hook(
        Arc::clone(&hook_enforce),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard_enforce.stream(sample_request_with_context("inspect numeric pipeline")),
        ),
    )
    .await
    .unwrap();
    let mut done_enforce = None;
    while let Some(item) = s_enforce.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            done_enforce = Some(resp);
        }
    }

    assert_eq!(done_enforce.unwrap().tool_calls[0].call_id.as_str(), "call_salvage_s2");
    assert_eq!(guard_enforce.salvaged_count(), 1);
    assert_eq!(guard_enforce.metrics().spin_salvaged_count(), 1);
    assert_eq!(prefix_guard.epoch(), 0);
    assert_eq!(hook_enforce.snapshot(), (1, Some(SalvageTrigger::SpinDetected)));

    let obs_enforce = hook_enforce.latest_observation().expect("observation recorded");
    assert_eq!(
        obs_enforce.ended_by,
        ReasoningEndedBy::Salvaged(SalvageTrigger::SpinDetected)
    );
    assert!(obs_enforce.chars < 6_500, "must cut short well before hard cap");
    assert!(obs_enforce.spin.s2_density >= DEFAULT_SPIN_SYMBOLIC_DENSITY_MIN);
    assert!(obs_enforce.spin.spin_score >= 0.5);

    let calls = inner_enforce.recorded_calls();
    assert_eq!(calls.len(), 2);
    let salvage_msg = calls[1].messages.last().unwrap().content.as_str();
    assert!(salvage_msg.contains("TAIL_SCRIPT_DRAFT"), "S2 salvage must keep tail draft");
    assert!(
        !salvage_msg.contains("HEAD_OPENING_MARKER"),
        "S2 salvage must retain tail only, not head"
    );

    // 2. Shadow mode: NEVER aborts early; records s2_density & spin_score on observation.
    let inner_shadow = Arc::new(ScriptedSpinProvider::new(vec![make_primary()]));
    let guard_shadow = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner_shadow) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 6_500,
                max_reasoning_secs: 60,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig {
                mode: SpinDetectorMode::Shadow,
                ..SpinDetectorConfig::default()
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook_shadow = Arc::new(ReasoningCallHook::default());
    let mut s_shadow = scope_reasoning_call_hook(
        Arc::clone(&hook_shadow),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard_shadow.stream(sample_request_with_context("inspect numeric pipeline")),
        ),
    )
    .await
    .unwrap();
    let mut done_shadow = None;
    while let Some(item) = s_shadow.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            done_shadow = Some(resp);
        }
    }

    assert_eq!(done_shadow.unwrap().tool_calls[0].call_id.as_str(), "call_primary");
    assert_eq!(guard_shadow.salvaged_count(), 0);
    assert_eq!(inner_shadow.recorded_calls().len(), 1);
    let obs_shadow = hook_shadow.latest_observation().expect("shadow observation recorded");
    assert_eq!(obs_shadow.ended_by, ReasoningEndedBy::Substantive);
    assert!(obs_shadow.spin.s2_density >= DEFAULT_SPIN_SYMBOLIC_DENSITY_MIN);
    assert!(obs_shadow.spin.spin_score >= 0.5);
}

#[tokio::test]
async fn novelty_saturation_shuffled_paraphrases_trips_s4_and_keeps_head_and_tail() {
    let circling_chunks = build_low_novelty_circling_chunks();
    let make_primary = || {
        let mut seq: Vec<LlmStreamChunk> = circling_chunks
            .iter()
            .cloned()
            .map(LlmStreamChunk::ReasoningDelta)
            .collect();
        seq.extend(tool_done_chunk("call_primary_s4", "check"));
        seq
    };

    let inner = Arc::new(ScriptedSpinProvider::new(vec![
        make_primary(),
        tool_done_chunk("call_salvage_s4", "run_now"),
    ]));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 6_500,
                max_reasoning_secs: 60,
            },
            salvage_head_chars: 140,
            salvage_tail_chars: 360,
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig {
                mode: SpinDetectorMode::Enforce,
                ..SpinDetectorConfig::default()
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningCallHook::default());
    let mut stream = scope_reasoning_call_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard.stream(sample_request_with_context("short prompt")),
        ),
    )
    .await
    .unwrap();
    while stream.recv().await.is_some() {}

    assert_eq!(guard.salvaged_count(), 1);
    assert_eq!(hook.snapshot(), (1, Some(SalvageTrigger::SpinDetected)));
    let obs = hook.latest_observation().unwrap();
    assert!(obs.spin.s1_echo < DEFAULT_SPIN_CONTEXT_ECHO_MAX);
    assert!(obs.spin.s2_density < 0.05);
    assert!(
        obs.spin.s4_novelty <= DEFAULT_SPIN_NOVELTY_RATIO_MIN,
        "expected saturated s4_novelty <= {}, got {}",
        DEFAULT_SPIN_NOVELTY_RATIO_MIN,
        obs.spin.s4_novelty
    );
    assert!(obs.spin.spin_score >= 0.5);

    let calls = inner.recorded_calls();
    assert_eq!(calls.len(), 2);
    let salvage_msg = calls[1].messages.last().unwrap().content.as_str();
    assert!(
        salvage_msg.contains("HEAD_OPENING_ANCHOR"),
        "S4 salvage must keep head anchor"
    );
    assert!(
        salvage_msg.contains("TAIL_LATEST_ANCHOR"),
        "S4 salvage must keep tail anchor"
    );
}

#[tokio::test]
async fn verbatim_context_echo_trips_s1_and_omits_salvage_excerpt() {
    let reference_context = [
        "The primary manifest declares service endpoints, retry intervals, and deterministic storage paths for every component.",
        "Worker processes read incoming records from the local queue and validate structural integrity before writing snapshots.",
        "Each snapshot archive preserves chronological ordering so downstream consumers replay historical entries consistently.",
        "Configuration overlays merge cleanly from base defaults through workspace settings without mutating immutable artifacts.",
        "Health checks monitor active channel throughput and emit structured summaries whenever queue latency climbs upward.",
        "Periodic compaction reclaims stale log segments after verifying that every committed checkpoint matches disk state.",
    ]
    .join(" ");
    let user_msg = format!("Reference specification:\n{reference_context}\n");

    let mut echo_chunks = Vec::new();
    for _ in 0..7 {
        echo_chunks.push(LlmStreamChunk::ReasoningDelta(format!(
            "{reference_context}\n"
        )));
    }
    echo_chunks.extend(tool_done_chunk("call_primary_s1", "noop"));

    let inner = Arc::new(ScriptedSpinProvider::new(vec![
        echo_chunks,
        tool_done_chunk("call_salvage_s1", "execute"),
    ]));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 6_500,
                max_reasoning_secs: 60,
            },
            salvage_head_chars: 200,
            salvage_tail_chars: 200,
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig {
                mode: SpinDetectorMode::Enforce,
                ..SpinDetectorConfig::default()
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningCallHook::default());
    let mut stream = scope_reasoning_call_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard.stream(sample_request_with_context(&user_msg)),
        ),
    )
    .await
    .unwrap();
    while stream.recv().await.is_some() {}

    assert_eq!(guard.salvaged_count(), 1);
    assert_eq!(hook.snapshot(), (1, Some(SalvageTrigger::SpinDetected)));
    let obs = hook.latest_observation().unwrap();
    assert!(
        obs.spin.s1_echo >= DEFAULT_SPIN_CONTEXT_ECHO_MAX,
        "expected high s1_echo, got {}",
        obs.spin.s1_echo
    );
    assert!(obs.spin.spin_score >= 0.5);

    let calls = inner.recorded_calls();
    assert_eq!(calls.len(), 2);
    let salvage_msg = calls[1].messages.last().unwrap().content.as_str();
    assert!(salvage_msg.contains("[REASONING BUDGET GUARD]"));
    assert!(
        !salvage_msg.contains("<reasoning_anchors>"),
        "S1 ContextEcho salvage must omit reasoning excerpt completely"
    );
    assert!(
        !salvage_msg.contains("primary manifest declares"),
        "S1 salvage must never echo back restated context"
    );

    // Shadow mode on identical verbatim echo stream: zero salvage, records s1_echo & spin_score.
    let mut shadow_echo = Vec::new();
    for _ in 0..7 {
        shadow_echo.push(LlmStreamChunk::ReasoningDelta(format!(
            "{reference_context}\n"
        )));
    }
    shadow_echo.extend(tool_done_chunk("call_shadow_s1", "noop"));
    let inner_shadow = Arc::new(ScriptedSpinProvider::new(vec![shadow_echo]));
    let guard_shadow = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner_shadow) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 6_500,
                max_reasoning_secs: 60,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig {
                mode: SpinDetectorMode::Shadow,
                ..SpinDetectorConfig::default()
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );
    let hook_shadow = Arc::new(ReasoningCallHook::default());
    let mut s_shadow = scope_reasoning_call_hook(
        Arc::clone(&hook_shadow),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard_shadow.stream(sample_request_with_context(&user_msg)),
        ),
    )
    .await
    .unwrap();
    while s_shadow.recv().await.is_some() {}
    assert_eq!(guard_shadow.salvaged_count(), 0);
    assert_eq!(inner_shadow.recorded_calls().len(), 1);
    let obs_shadow = hook_shadow.latest_observation().unwrap();
    assert_eq!(obs_shadow.ended_by, ReasoningEndedBy::Substantive);
    assert!(obs_shadow.spin.s1_echo >= DEFAULT_SPIN_CONTEXT_ECHO_MAX);
    assert!(obs_shadow.spin.spin_score >= 0.5);
}

#[tokio::test]
async fn substantive_tool_call_with_long_hex_code_is_immune_even_in_enforce_mode() {
    let huge_hex_script: String = (0..180)
        .map(|i| format!("x_{i} = (0x{:04x} ^ 0x{:04x}) + {}\n", i * 7 + 0x1000, i * 13 + 0x2000, i + 9))
        .collect();
    assert!(huge_hex_script.len() > 5_000);
    let tc = ToolCallSpec {
        call_id: "call_long_hex_script".to_owned().into(),
        name: "run_tool".to_owned(),
        arguments: json!({ "script": huge_hex_script }),
        opaque_state: None,
    };

    let mut chunks = vec![
        LlmStreamChunk::ReasoningDelta("Run a single script to compute the table.".to_owned()),
        LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: Some("call_long_hex_script".to_owned()),
            name: Some("run_tool".to_owned()),
            arguments_delta: serde_json::to_string(&tc.arguments).unwrap(),
        },
    ];
    // Even if trailing ReasoningDelta chunks arrive after ToolCallDelta, Substantive phase is immune.
    for part in build_non_repeating_math_stream() {
        chunks.push(LlmStreamChunk::ReasoningDelta(part));
    }
    chunks.push(LlmStreamChunk::Done(LlmResponse {
        content: String::new(),
        reasoning_content: None,
        tool_calls: vec![tc.clone()],
        usage: TokenUsage::default(),
        model: "test-model".to_owned(),
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    }));

    let inner = Arc::new(ScriptedSpinProvider::new(vec![chunks]));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 4_000,
                max_reasoning_secs: 60,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig {
                mode: SpinDetectorMode::Enforce,
                warmup_chars: 500,
                window_chars: 256,
                consecutive_windows: 1,
                min_cap_chars: 600,
                ..SpinDetectorConfig::default()
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningCallHook::default());
    let mut stream = scope_reasoning_call_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard.stream(sample_request_with_context("generate script")),
        ),
    )
    .await
    .unwrap();
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_resp = Some(resp);
        }
    }

    assert_eq!(final_resp.unwrap().tool_calls, vec![tc]);
    assert_eq!(guard.salvaged_count(), 0);
    assert_eq!(inner.recorded_calls().len(), 1);
    let obs = hook.latest_observation().unwrap();
    assert_eq!(obs.ended_by, ReasoningEndedBy::Substantive);
    assert_eq!(obs.spin, SpinObservation::default());

    // TextDelta transition likewise grants full phase immunity.
    let mut text_chunks = vec![
        LlmStreamChunk::ReasoningDelta("Emit final summary.".to_owned()),
        LlmStreamChunk::TextDelta(huge_hex_script.clone()),
    ];
    for part in build_non_repeating_math_stream() {
        text_chunks.push(LlmStreamChunk::ReasoningDelta(part));
    }
    text_chunks.push(LlmStreamChunk::Done(LlmResponse {
        content: huge_hex_script,
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        model: "test-model".to_owned(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }));
    let inner_text = Arc::new(ScriptedSpinProvider::new(vec![text_chunks]));
    let guard_text = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner_text) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 4_000,
                max_reasoning_secs: 60,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig {
                mode: SpinDetectorMode::Enforce,
                warmup_chars: 500,
                window_chars: 256,
                consecutive_windows: 1,
                min_cap_chars: 600,
                ..SpinDetectorConfig::default()
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );
    let mut s_text = guard_text
        .stream(sample_request_with_context("emit text"))
        .await
        .unwrap();
    while s_text.recv().await.is_some() {}
    assert_eq!(guard_text.salvaged_count(), 0);
    assert_eq!(inner_text.recorded_calls().len(), 1);
}

#[tokio::test]
async fn mode_off_produces_zero_behavioral_change_and_default_spin_observation() {
    let mut chunks: Vec<LlmStreamChunk> = build_non_repeating_math_stream()
        .into_iter()
        .map(LlmStreamChunk::ReasoningDelta)
        .collect();
    chunks.extend(tool_done_chunk("call_off_mode", "execute"));

    let inner = Arc::new(ScriptedSpinProvider::new(vec![chunks]));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 6_500,
                max_reasoning_secs: 60,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig::default(), // Off
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningCallHook::default());
    let mut stream = scope_reasoning_call_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard.stream(sample_request_with_context("inspect pipeline")),
        ),
    )
    .await
    .unwrap();
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_resp = Some(resp);
        }
    }

    assert_eq!(final_resp.unwrap().tool_calls[0].call_id.as_str(), "call_off_mode");
    assert_eq!(guard.salvaged_count(), 0);
    assert_eq!(inner.recorded_calls().len(), 1);
    let obs = hook.latest_observation().unwrap();
    assert_eq!(obs.ended_by, ReasoningEndedBy::Substantive);
    assert_eq!(obs.spin, SpinObservation::default());
}

#[tokio::test]
async fn english_prose_with_hex_letters_does_not_trigger_enforce_mode() {
    let prose = build_hex_letter_english_prose();
    let mut chunks = vec![LlmStreamChunk::ReasoningDelta(prose)];
    chunks.extend(tool_done_chunk("call_prose_ok", "check"));

    let inner = Arc::new(ScriptedSpinProvider::new(vec![chunks]));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 12_000,
                max_reasoning_secs: 60,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            spin: SpinDetectorConfig {
                mode: SpinDetectorMode::Enforce,
                ..SpinDetectorConfig::default()
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningCallHook::default());
    let mut stream = scope_reasoning_call_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard.stream(sample_request_with_context("review notes")),
        ),
    )
    .await
    .unwrap();
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_resp = Some(resp);
        }
    }

    assert_eq!(final_resp.unwrap().tool_calls[0].call_id.as_str(), "call_prose_ok");
    assert_eq!(guard.salvaged_count(), 0);
    assert_eq!(inner.recorded_calls().len(), 1);
    let obs = hook.latest_observation().unwrap();
    assert_eq!(obs.ended_by, ReasoningEndedBy::Substantive);
    assert!(obs.spin.s2_density < 0.05);
    assert_eq!(obs.spin.spin_score, 0.0);
}

#[test]
fn s2_independent_enforce_caps_symbolic_spin_while_s1_remains_shadow() {
    let cfg = SpinDetectorConfig {
        mode: SpinDetectorMode::Shadow,
        warmup_chars: 1_024,
        window_chars: 256,
        consecutive_windows: 2,
        symbolic_density_min: 0.35,
        symbolic_density_mode: Some(SpinDetectorMode::Enforce),
        symbolic_density_max_cap_chars: Some(4_500),
        ..SpinDetectorConfig::default()
    };

    // S1 echo alone stays shadow: tripped() records it, enforced_tripped() stays None.
    let echo_src = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima ".repeat(12);
    let mut det_echo = ReasoningSpinDetector::new(cfg, &[ChatMessage::user(echo_src.clone())]);
    det_echo.push(&echo_src);
    det_echo.push(&echo_src);
    assert_eq!(det_echo.tripped(), Some(SpinSignalKind::ContextEcho));
    assert_eq!(det_echo.enforced_tripped(), None);
    assert_eq!(det_echo.effective_cap_chars(20_000), None);
    assert!(!det_echo.enforce_exceeded(20_000, 10_000));

    // S2 symbolic density enforces independently with the explicit 4_500 char ceiling.
    let mut det_s2 = ReasoningSpinDetector::new(cfg, &[ChatMessage::user("check transform")]);
    let dense = "0x41 ^ 0x13 = 0x52, 0x42 + 0x07 = 0x49, 0x43 ^ 0xff = 0xbc; ".repeat(35);
    det_s2.push(&dense);
    assert_eq!(det_s2.enforced_tripped(), Some(SpinSignalKind::SymbolicDensity));
    assert_eq!(det_s2.effective_cap_chars(20_000), Some(4_500));
    assert!(!det_s2.enforce_exceeded(20_000, 4_499));
    assert!(det_s2.enforce_exceeded(20_000, 4_500));
}

#[test]
fn s5_backtrack_churn_separates_linear_analysis_from_mental_simulation() {
    let linear_prose = "First inspect the contract constructor and storage layout. \
        The vault tracks user shares against underlying assets using a standard accounting accumulator. \
        Next verify how deposits mint shares and whether fee rounding favors the protocol. \
        Finally write a small Foundry test script to validate the boundary condition directly. "
        .repeat(10);
    let linear_rate = compute_backtrack_per_kchars(&linear_prose);
    assert!(
        linear_rate < 3.0,
        "healthy linear analysis should stay well below S5 threshold, got {linear_rate}"
    );

    let churn_prose = "Wait, no, actually if stack pops item A -> frame B -> dict C -> TypeError, \
        hmm hold on, what if we swap attr -> push -> pop -> build? No! Wait, let me trace again: \
        actually nope, oops that fails -> argh, try again, wait what if we chain X -> Y -> Z? "
        .repeat(12);
    let churn_rate = compute_backtrack_per_kchars(&churn_prose);
    assert!(
        churn_rate >= 10.0,
        "high-backtracking prose simulation should exceed S5 threshold, got {churn_rate}"
    );

    let cfg = SpinDetectorConfig {
        mode: SpinDetectorMode::Shadow,
        warmup_chars: 512,
        window_chars: 256,
        consecutive_windows: 2,
        backtrack_per_kchars_min: 8.0,
        backtrack_churn_mode: Some(SpinDetectorMode::Enforce),
        backtrack_churn_max_cap_chars: Some(12_000),
        ..SpinDetectorConfig::default()
    };

    let mut det_linear = ReasoningSpinDetector::new(cfg, &[ChatMessage::user("audit")]);
    det_linear.push(&linear_prose);
    assert_eq!(det_linear.enforced_tripped(), None);

    let mut det_churn = ReasoningSpinDetector::new(cfg, &[ChatMessage::user("audit")]);
    det_churn.push(&churn_prose);
    assert_eq!(det_churn.tripped(), Some(SpinSignalKind::BacktrackChurn));
    assert_eq!(det_churn.enforced_tripped(), Some(SpinSignalKind::BacktrackChurn));
    assert_eq!(det_churn.effective_cap_chars(100_000), Some(12_000));
    assert!(det_churn.observation().s5_backtrack >= 10.0);
}
