//! Content-level, 100% domain-agnostic streaming spin detector for `PureReasoning` streams.
//!
//! Computes three O(N), fixed-bounded-memory signals over consecutive `window_chars` windows
//! strictly during the `PureReasoning` phase:
//! - **S1 (`s1_echo`)**: Context Echo Ratio against token 4-gram shingles from the trailing 8 KiB
//!   of input `messages`.
//! - **S2 (`s2_density`)**: Symbolic / numeric computation density (`0x`-prefixed or digit-bearing
//!   numeric/hex tokens plus arithmetic/bitwise operators; plain alphabetic words containing `a-f`
//!   are never misclassified as hex).
//! - **S4 (`s4_novelty`)**: 4-gram novelty ratio against a fixed-size Bloom bitset of previously
//!   seen reasoning 4-grams.
//!
//! Operating modes:
//! - [`SpinDetectorMode::Off`] (default, D9): zero-allocation no-op preserving prior behavior.
//! - [`SpinDetectorMode::Shadow`]: computes and records [`SpinObservation`] without aborting.
//! - [`SpinDetectorMode::Enforce`]: dynamically shrinks `effective_cap` once a signal persists
//!   for `consecutive_windows` after `warmup_chars` and supplies [`SpinSignalKind`] for
//!   signal-tailored salvage excerpts.

use qioqio_core::ChatMessage;
use serde::{Deserialize, Serialize};

use crate::reasoning_guard_obs::SpinObservation;

/// Default cumulative pure-reasoning character warmup before spin signals can trip.
pub const DEFAULT_SPIN_WARMUP_CHARS: usize = 2_500;
/// Default sliding evaluation window size in Unicode scalar characters.
pub const DEFAULT_SPIN_WINDOW_CHARS: usize = 512;
/// Default consecutive breaching windows required to trip a spin signal.
pub const DEFAULT_SPIN_CONSECUTIVE_WINDOWS: usize = 2;
/// Default S2 symbolic/numeric computation density threshold (`[0.0, 1.0]`).
pub const DEFAULT_SPIN_SYMBOLIC_DENSITY_MIN: f32 = 0.35;
/// Default S4 minimum 4-gram novelty ratio (`[0.0, 1.0]`); values at or below indicate saturation.
pub const DEFAULT_SPIN_NOVELTY_RATIO_MIN: f32 = 0.35;
/// Default S5 backtracking / mental-simulation churn threshold (discourse reversals + trace
/// arrows per 1,000 Unicode chars). Healthy long analysis typically stays around 1.5–3.0/kchars,
/// while prose mental-simulation loops reach 9–40/kchars.
pub const DEFAULT_SPIN_BACKTRACK_PER_KCHARS_MIN: f32 = 8.0;
/// Default S1 maximum context echo ratio (`[0.0, 1.0]`); values at or above indicate restatement.
pub const DEFAULT_SPIN_CONTEXT_ECHO_MAX: f32 = 0.55;
/// Default minimum effective pure-reasoning cap (chars) in [`SpinDetectorMode::Enforce`].
pub const DEFAULT_SPIN_MIN_CAP_CHARS: usize = 3_500;
/// Default cap shrink factor `k` in `effective_cap = max(min_cap, hard_cap * (1 - k * spin))`.
pub const DEFAULT_SPIN_CAP_SHRINK_FACTOR: f32 = 0.6;
/// Maximum trailing bytes of input `messages` hashed into the S1 context shingle bitset.
pub const DEFAULT_SPIN_CONTEXT_TAIL_BYTES: usize = 8 * 1024;

/// Fixed Bloom filter capacity: 512 * 64 = 32,768 bits (4 KiB) per bitset with k = 2 probes.
const BLOOM_WORDS: usize = 512;
const BLOOM_BITS: usize = BLOOM_WORDS * 64;
const BLOOM_MASK: u64 = (BLOOM_BITS as u64) - 1;
const MIN_SHINGLES_PER_WINDOW: usize = 4;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// Operating mode for [`ReasoningSpinDetector`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpinDetectorMode {
    /// Disabled (default): zero overhead and zero behavioral change.
    #[default]
    Off,
    /// Observe and report [`SpinObservation`] metrics without enforcing early salvage.
    Shadow,
    /// Dynamically tighten effective pure-reasoning caps when spin persists past warmup.
    Enforce,
}

/// Primary spin signal responsible for tripping [`ReasoningSpinDetector`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpinSignalKind {
    /// Reasoning is restating trailing input context verbatim (S1).
    ContextEcho,
    /// Reasoning is dominated by symbolic/numeric manual computation (S2).
    SymbolicDensity,
    /// Reasoning 4-gram novelty has saturated without new content (S4).
    NoveltySaturation,
    /// Reasoning is churning in high-frequency backtracking / prose mental-simulation loops (S5).
    BacktrackChurn,
}

impl SpinSignalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ContextEcho => "context_echo",
            Self::SymbolicDensity => "symbolic_density",
            Self::NoveltySaturation => "novelty_saturation",
            Self::BacktrackChurn => "backtrack_churn",
        }
    }
}

/// Typed configuration for [`ReasoningSpinDetector`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpinDetectorConfig {
    pub mode: SpinDetectorMode,
    pub warmup_chars: usize,
    pub window_chars: usize,
    pub consecutive_windows: usize,
    pub symbolic_density_min: f32,
    pub novelty_ratio_min: f32,
    pub context_echo_max: f32,
    pub min_cap_chars: usize,
    pub cap_shrink_factor: f32,
    /// Optional independent operating mode for S2 (`SymbolicDensity`). When `None`, inherits
    /// [`Self::mode`] so S2 can be enforced while S1/S4 remain in `Shadow` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbolic_density_mode: Option<SpinDetectorMode>,
    /// Optional explicit pure-reasoning character ceiling enforced when S2 (`SymbolicDensity`)
    /// trips in `Enforce` mode (tighter than the generic `cap_shrink_factor` curve).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbolic_density_max_cap_chars: Option<usize>,
    /// Minimum S5 backtracking/simulation churn density (events per 1,000 chars) to breach a
    /// window (`0.0` disables S5).
    #[serde(default = "default_backtrack_per_kchars_min")]
    pub backtrack_per_kchars_min: f32,
    /// Optional independent operating mode for S5 (`BacktrackChurn`). When `None`, inherits
    /// [`Self::mode`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrack_churn_mode: Option<SpinDetectorMode>,
    /// Optional explicit pure-reasoning character ceiling enforced when S5 (`BacktrackChurn`)
    /// trips in `Enforce` mode (used when async supervision is disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrack_churn_max_cap_chars: Option<usize>,
    /// Optional independent operating mode for S4 (`NoveltySaturation`). When `None`, inherits
    /// [`Self::mode`] so interactive sessions can enforce S4 novelty-collapse protection without
    /// enabling S1/S2/S5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub novelty_saturation_mode: Option<SpinDetectorMode>,
}

fn default_backtrack_per_kchars_min() -> f32 {
    DEFAULT_SPIN_BACKTRACK_PER_KCHARS_MIN
}

impl Default for SpinDetectorConfig {
    fn default() -> Self {
        Self {
            mode: SpinDetectorMode::Off,
            warmup_chars: DEFAULT_SPIN_WARMUP_CHARS,
            window_chars: DEFAULT_SPIN_WINDOW_CHARS,
            consecutive_windows: DEFAULT_SPIN_CONSECUTIVE_WINDOWS,
            symbolic_density_min: DEFAULT_SPIN_SYMBOLIC_DENSITY_MIN,
            novelty_ratio_min: DEFAULT_SPIN_NOVELTY_RATIO_MIN,
            context_echo_max: DEFAULT_SPIN_CONTEXT_ECHO_MAX,
            min_cap_chars: DEFAULT_SPIN_MIN_CAP_CHARS,
            cap_shrink_factor: DEFAULT_SPIN_CAP_SHRINK_FACTOR,
            symbolic_density_mode: None,
            symbolic_density_max_cap_chars: None,
            backtrack_per_kchars_min: DEFAULT_SPIN_BACKTRACK_PER_KCHARS_MIN,
            backtrack_churn_mode: None,
            backtrack_churn_max_cap_chars: None,
            novelty_saturation_mode: None,
        }
    }
}

impl SpinDetectorConfig {
    pub fn effective_mode_for(self, kind: SpinSignalKind) -> SpinDetectorMode {
        match kind {
            SpinSignalKind::SymbolicDensity => self.symbolic_density_mode.unwrap_or(self.mode),
            SpinSignalKind::BacktrackChurn => self.backtrack_churn_mode.unwrap_or(self.mode),
            SpinSignalKind::NoveltySaturation => self.novelty_saturation_mode.unwrap_or(self.mode),
            SpinSignalKind::ContextEcho => self.mode,
        }
    }

    pub fn is_active(self) -> bool {
        let any_mode_on = self.mode != SpinDetectorMode::Off
            || self
                .symbolic_density_mode
                .is_some_and(|m| m != SpinDetectorMode::Off)
            || self
                .backtrack_churn_mode
                .is_some_and(|m| m != SpinDetectorMode::Off)
            || self
                .novelty_saturation_mode
                .is_some_and(|m| m != SpinDetectorMode::Off);
        any_mode_on && self.window_chars > 0
    }

    /// Computes dynamic Enforce-mode cap:
    /// `effective_cap = max(min_cap_chars, hard_cap * (1.0 - cap_shrink_factor * spin_score))`
    /// clamped never to exceed a positive `hard_cap_chars`. When `hard_cap_chars == 0`, falls
    /// back to `min_cap_chars`.
    pub fn effective_cap_chars(self, hard_cap_chars: usize, spin_score: f32) -> usize {
        if hard_cap_chars == 0 {
            return self.min_cap_chars;
        }
        let score = if spin_score.is_finite() {
            spin_score.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let shrink = if self.cap_shrink_factor.is_finite() {
            (self.cap_shrink_factor.clamp(0.0, 1.0) * score).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let scaled = ((hard_cap_chars as f64) * (1.0 - f64::from(shrink))).round() as usize;
        scaled.max(self.min_cap_chars).min(hard_cap_chars)
    }
}

/// Optional per-model override fields merged onto [`SpinDetectorConfig`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SpinDetectorOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SpinDetectorMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warmup_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consecutive_windows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbolic_density_min: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub novelty_ratio_min: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_echo_max: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cap_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_shrink_factor: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbolic_density_mode: Option<SpinDetectorMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbolic_density_max_cap_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrack_per_kchars_min: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrack_churn_mode: Option<SpinDetectorMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrack_churn_max_cap_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub novelty_saturation_mode: Option<SpinDetectorMode>,
}

impl SpinDetectorOverride {
    pub fn apply_to(self, cfg: &mut SpinDetectorConfig) {
        if let Some(v) = self.mode {
            cfg.mode = v;
        }
        if let Some(v) = self.warmup_chars {
            cfg.warmup_chars = v;
        }
        if let Some(v) = self.window_chars {
            cfg.window_chars = v;
        }
        if let Some(v) = self.consecutive_windows {
            cfg.consecutive_windows = v;
        }
        if let Some(v) = self.symbolic_density_min {
            cfg.symbolic_density_min = v.clamp(0.0, 1.0);
        }
        if let Some(v) = self.novelty_ratio_min {
            cfg.novelty_ratio_min = v.clamp(0.0, 1.0);
        }
        if let Some(v) = self.context_echo_max {
            cfg.context_echo_max = v.clamp(0.0, 1.0);
        }
        if let Some(v) = self.min_cap_chars {
            cfg.min_cap_chars = v;
        }
        if let Some(v) = self.cap_shrink_factor {
            cfg.cap_shrink_factor = v.clamp(0.0, 1.0);
        }
        if let Some(v) = self.symbolic_density_mode {
            cfg.symbolic_density_mode = Some(v);
        }
        if let Some(v) = self.symbolic_density_max_cap_chars {
            cfg.symbolic_density_max_cap_chars = Some(v);
        }
        if let Some(v) = self.backtrack_per_kchars_min {
            cfg.backtrack_per_kchars_min = v.max(0.0);
        }
        if let Some(v) = self.backtrack_churn_mode {
            cfg.backtrack_churn_mode = Some(v);
        }
        if let Some(v) = self.backtrack_churn_max_cap_chars {
            cfg.backtrack_churn_max_cap_chars = Some(v);
        }
        if let Some(v) = self.novelty_saturation_mode {
            cfg.novelty_saturation_mode = Some(v);
        }
    }
}

/// Fixed-size heap-allocated Bloom bitset (4 KiB, k = 2 probes, zero stack bloat in async tasks).
#[derive(Debug)]
struct FixedBloom {
    bits: Box<[u64]>,
    non_empty: bool,
}

impl FixedBloom {
    fn new() -> Self {
        Self {
            bits: vec![0u64; BLOOM_WORDS].into_boxed_slice(),
            non_empty: false,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        !self.non_empty
    }

    #[inline]
    fn bit_loc(hash: u64) -> (usize, u64) {
        let idx = (hash & BLOOM_MASK) as usize;
        (idx >> 6, 1u64 << (idx & 63))
    }

    #[inline]
    fn contains(&self, h1: u64, h2: u64) -> bool {
        let (w1, m1) = Self::bit_loc(h1);
        let (w2, m2) = Self::bit_loc(h2);
        (self.bits[w1] & m1) != 0 && (self.bits[w2] & m2) != 0
    }

    #[inline]
    fn insert(&mut self, h1: u64, h2: u64) {
        let (w1, m1) = Self::bit_loc(h1);
        let (w2, m2) = Self::bit_loc(h2);
        self.bits[w1] |= m1;
        self.bits[w2] |= m2;
        self.non_empty = true;
    }

    #[inline]
    fn insert_if_new(&mut self, h1: u64, h2: u64) -> bool {
        let seen = self.contains(h1, h2);
        if !seen {
            self.insert(h1, h2);
        }
        !seen
    }
}

#[derive(Debug)]
struct SpinDetectorState {
    config: SpinDetectorConfig,
    context_bloom: FixedBloom,
    seen_bloom: FixedBloom,
    window_buf: String,
    window_chars: usize,
    processed_chars: usize,
    completed_windows: usize,
    s1_streak: usize,
    s2_streak: usize,
    s4_streak: usize,
    s5_streak: usize,
    obs: SpinObservation,
    tripped: Option<SpinSignalKind>,
    enforced_tripped: Option<SpinSignalKind>,
}

impl SpinDetectorState {
    fn new(config: SpinDetectorConfig, messages: &[ChatMessage]) -> Self {
        let context_bloom = build_context_bloom(messages, DEFAULT_SPIN_CONTEXT_TAIL_BYTES);
        Self {
            config,
            context_bloom,
            seen_bloom: FixedBloom::new(),
            window_buf: String::with_capacity(config.window_chars.min(2_048)),
            window_chars: 0,
            processed_chars: 0,
            completed_windows: 0,
            s1_streak: 0,
            s2_streak: 0,
            s4_streak: 0,
            s5_streak: 0,
            obs: SpinObservation::default(),
            tripped: None,
            enforced_tripped: None,
        }
    }

    fn push(&mut self, delta: &str) -> Option<SpinSignalKind> {
        let win_len = self.config.window_chars;
        for ch in delta.chars() {
            self.window_buf.push(ch);
            self.window_chars += 1;
            self.processed_chars += 1;
            if self.window_chars >= win_len {
                self.evaluate_window();
                self.window_buf.clear();
                self.window_chars = 0;
            }
        }
        self.tripped
    }

    fn evaluate_window(&mut self) {
        let mut total_4grams = 0usize;
        let mut echo_hits = 0usize;
        let mut new_4grams = 0usize;
        let has_context = !self.context_bloom.is_empty();

        visit_token_4grams(&self.window_buf, |gram| {
            let (h1, h2) = hash_4gram(gram);
            total_4grams += 1;
            if has_context && self.context_bloom.contains(h1, h2) {
                echo_hits += 1;
            }
            if self.seen_bloom.insert_if_new(h1, h2) {
                new_4grams += 1;
            }
        });

        let has_enough_shingles = total_4grams >= MIN_SHINGLES_PER_WINDOW;
        let w_s1 = if has_context && has_enough_shingles {
            (echo_hits as f32 / total_4grams as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let w_s2 = compute_symbolic_density(&self.window_buf);
        let w_s4 = if has_enough_shingles {
            (new_4grams as f32 / total_4grams as f32).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let w_s5 = compute_backtrack_per_kchars(&self.window_buf);

        if self.completed_windows == 0 {
            self.obs.s1_echo = w_s1;
            self.obs.s2_density = w_s2;
            self.obs.s4_novelty = w_s4;
            self.obs.s5_backtrack = w_s5;
        } else {
            self.obs.s1_echo = self.obs.s1_echo.max(w_s1);
            self.obs.s2_density = self.obs.s2_density.max(w_s2);
            self.obs.s4_novelty = self.obs.s4_novelty.min(w_s4);
            self.obs.s5_backtrack = self.obs.s5_backtrack.max(w_s5);
        }
        self.completed_windows += 1;

        let s1_breach = has_context
            && has_enough_shingles
            && self.config.context_echo_max > 0.0
            && w_s1 >= self.config.context_echo_max;
        let s2_breach =
            self.config.symbolic_density_min > 0.0 && w_s2 >= self.config.symbolic_density_min;
        let s4_breach = has_enough_shingles
            && self.config.novelty_ratio_min > 0.0
            && w_s4 <= self.config.novelty_ratio_min;
        let s5_breach = self.config.backtrack_per_kchars_min > 0.0
            && w_s5 >= self.config.backtrack_per_kchars_min;

        self.s1_streak = if s1_breach { self.s1_streak + 1 } else { 0 };
        self.s2_streak = if s2_breach { self.s2_streak + 1 } else { 0 };
        self.s4_streak = if s4_breach { self.s4_streak + 1 } else { 0 };
        self.s5_streak = if s5_breach { self.s5_streak + 1 } else { 0 };

        if self.processed_chars < self.config.warmup_chars {
            return;
        }

        let required = self.config.consecutive_windows.max(1);
        let streak_scale = |streak: usize| ((streak as f32) / (required as f32)).min(1.0);

        let s1_score = upper_severity(w_s1, self.config.context_echo_max) * streak_scale(self.s1_streak);
        let s2_score =
            upper_severity(w_s2, self.config.symbolic_density_min) * streak_scale(self.s2_streak);
        let s4_score =
            lower_severity(w_s4, self.config.novelty_ratio_min) * streak_scale(self.s4_streak);
        let s5_score =
            rate_upper_severity(w_s5, self.config.backtrack_per_kchars_min) * streak_scale(self.s5_streak);
        let window_score = s1_score.max(s2_score).max(s4_score).max(s5_score).clamp(0.0, 1.0);
        self.obs.spin_score = self.obs.spin_score.max(window_score);

        // Priority order when multiple signals trip simultaneously:
        // ContextEcho > BacktrackChurn / SymbolicDensity > NoveltySaturation.
        let merge_trip = |prev: Option<SpinSignalKind>, kind: SpinSignalKind| match prev {
            Some(SpinSignalKind::ContextEcho) => Some(SpinSignalKind::ContextEcho),
            Some(SpinSignalKind::BacktrackChurn)
                if matches!(
                    kind,
                    SpinSignalKind::SymbolicDensity | SpinSignalKind::NoveltySaturation
                ) =>
            {
                Some(SpinSignalKind::BacktrackChurn)
            }
            Some(SpinSignalKind::SymbolicDensity) if kind == SpinSignalKind::NoveltySaturation => {
                Some(SpinSignalKind::SymbolicDensity)
            }
            _ => Some(kind),
        };
        for (breached, kind) in [
            (self.s1_streak >= required, SpinSignalKind::ContextEcho),
            (self.s5_streak >= required, SpinSignalKind::BacktrackChurn),
            (self.s2_streak >= required, SpinSignalKind::SymbolicDensity),
            (
                self.s4_streak >= required,
                SpinSignalKind::NoveltySaturation,
            ),
        ] {
            if !breached {
                continue;
            }
            let sig_mode = self.config.effective_mode_for(kind);
            if sig_mode != SpinDetectorMode::Off {
                self.tripped = merge_trip(self.tripped, kind);
            }
            if sig_mode == SpinDetectorMode::Enforce {
                self.enforced_tripped = merge_trip(self.enforced_tripped, kind);
            }
        }
    }
}

/// Streaming content-level spin detector attached to a single guarded `PureReasoning` call.
///
/// Allocates nothing when [`SpinDetectorConfig::mode`] is [`SpinDetectorMode::Off`].
#[derive(Debug)]
pub struct ReasoningSpinDetector {
    state: Option<Box<SpinDetectorState>>,
}

impl ReasoningSpinDetector {
    /// Initializes a detector from `config` and hashes up to 8 KiB of trailing input `messages`
    /// for S1 context-echo scoring (zero allocation when `mode == Off`).
    pub fn new(config: SpinDetectorConfig, messages: &[ChatMessage]) -> Self {
        if !config.is_active() {
            return Self { state: None };
        }
        Self {
            state: Some(Box::new(SpinDetectorState::new(config, messages))),
        }
    }

    pub fn is_active(&self) -> bool {
        self.state.is_some()
    }

    /// Consumes a `PureReasoning` delta chunk and returns the tripped [`SpinSignalKind`], if any.
    pub fn push(&mut self, delta: &str) -> Option<SpinSignalKind> {
        self.state.as_deref_mut()?.push(delta)
    }

    /// Returns the accumulated [`SpinObservation`] (`Default` zero values when `mode == Off`).
    pub fn observation(&self) -> SpinObservation {
        self.state
            .as_deref()
            .map_or_else(SpinObservation::default, |st| st.obs)
    }

    /// Returns the tripped [`SpinSignalKind`], if any signal persisted past warmup.
    pub fn tripped(&self) -> Option<SpinSignalKind> {
        self.state.as_deref().and_then(|st| st.tripped)
    }

    /// Returns the highest-priority tripped [`SpinSignalKind`] operating in `Enforce` mode.
    pub fn enforced_tripped(&self) -> Option<SpinSignalKind> {
        self.state.as_deref().and_then(|st| st.enforced_tripped)
    }

    /// Returns the tightened Enforce-mode character cap once an enforced signal has tripped, or
    /// `None` when only `Off`/`Shadow` signals have tripped.
    pub fn effective_cap_chars(&self, hard_cap_chars: usize) -> Option<usize> {
        let st = self.state.as_deref()?;
        let enforced_kind = st.enforced_tripped?;
        let mut cap = st
            .config
            .effective_cap_chars(hard_cap_chars, st.obs.spin_score);
        if enforced_kind == SpinSignalKind::SymbolicDensity
            && let Some(s2_cap) = st.config.symbolic_density_max_cap_chars.filter(|&c| c > 0)
        {
            cap = if hard_cap_chars > 0 {
                cap.min(s2_cap).min(hard_cap_chars)
            } else {
                s2_cap
            };
        }
        if enforced_kind == SpinSignalKind::BacktrackChurn
            && let Some(s5_cap) = st.config.backtrack_churn_max_cap_chars.filter(|&c| c > 0)
        {
            cap = if hard_cap_chars > 0 {
                cap.min(s5_cap).min(hard_cap_chars)
            } else {
                s5_cap
            };
        }
        Some(cap)
    }

    /// Returns `true` iff `mode == Enforce`, a signal has tripped, and `total_reasoning_chars`
    /// has reached the tightened effective cap.
    pub fn enforce_exceeded(&self, hard_cap_chars: usize, total_reasoning_chars: usize) -> bool {
        let Some(eff_cap) = self.effective_cap_chars(hard_cap_chars) else {
            return false;
        };
        eff_cap > 0 && total_reasoning_chars >= eff_cap
    }
}

fn upper_severity(value: f32, threshold: f32) -> f32 {
    if threshold <= 0.0 || value < threshold {
        return 0.0;
    }
    let headroom = (1.0 - threshold).max(0.05);
    let excess = ((value - threshold) / headroom).clamp(0.0, 1.0);
    (0.5 + 0.5 * excess).clamp(0.0, 1.0)
}

fn lower_severity(value: f32, threshold: f32) -> f32 {
    if threshold <= 0.0 || value > threshold {
        return 0.0;
    }
    let deficit = ((threshold - value) / threshold.max(0.05)).clamp(0.0, 1.0);
    (0.5 + 0.5 * deficit).clamp(0.0, 1.0)
}

fn rate_upper_severity(value: f32, threshold: f32) -> f32 {
    if threshold <= 0.0 || value < threshold {
        return 0.0;
    }
    let excess = ((value - threshold) / threshold.max(1.0)).clamp(0.0, 1.0);
    (0.5 + 0.5 * excess).clamp(0.0, 1.0)
}

fn tail_utf8_slice(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn build_context_bloom(messages: &[ChatMessage], max_tail_bytes: usize) -> FixedBloom {
    let mut bloom = FixedBloom::new();
    let mut remaining = max_tail_bytes;
    for msg in messages.iter().rev() {
        if remaining == 0 {
            break;
        }
        if msg.content.is_empty() {
            continue;
        }
        let slice = tail_utf8_slice(&msg.content, remaining);
        remaining = remaining.saturating_sub(slice.len());
        visit_token_4grams(slice, |gram| {
            let (h1, h2) = hash_4gram(gram);
            bloom.insert(h1, h2);
        });
    }
    bloom
}

#[inline]
fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn hash_4gram(gram: [u64; 4]) -> (u64, u64) {
    let mut acc = FNV_OFFSET_BASIS;
    for v in gram {
        acc ^= v;
        acc = acc.wrapping_mul(FNV_PRIME);
    }
    let h1 = splitmix64(acc);
    let h2 = splitmix64(acc ^ 0x517c_c1b7_2722_0a95);
    (h1, h2)
}

#[inline]
fn push_token<F: FnMut([u64; 4])>(
    tok_hash: u64,
    ring: &mut [u64; 4],
    clause_len: &mut usize,
    on_4gram: &mut F,
) {
    ring[0] = ring[1];
    ring[1] = ring[2];
    ring[2] = ring[3];
    ring[3] = tok_hash;
    *clause_len += 1;
    if *clause_len >= 4 {
        on_4gram(*ring);
    }
}

/// Extracts normalized token 4-grams (ASCII lowercase words + individual non-ASCII alphanumeric
/// characters so CJK scripts form character 4-grams naturally).
fn visit_token_4grams<F: FnMut([u64; 4])>(text: &str, mut on_4gram: F) {
    let mut ring = [0u64; 4];
    let mut clause_len = 0usize;
    let mut word_buf = String::with_capacity(32);

    let flush_word = |word_buf: &mut String,
                      ring: &mut [u64; 4],
                      clause_len: &mut usize,
                      on_4gram: &mut F| {
        if word_buf.is_empty() {
            return;
        }
        let tok_hash = fnv1a_bytes(word_buf.as_bytes());
        word_buf.clear();
        push_token(tok_hash, ring, clause_len, on_4gram);
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word_buf.push(ch.to_ascii_lowercase());
        } else {
            flush_word(&mut word_buf, &mut ring, &mut clause_len, &mut on_4gram);
            if !ch.is_ascii() && ch.is_alphanumeric() {
                let mut utf8 = [0u8; 4];
                let enc = ch.encode_utf8(&mut utf8);
                let tok_hash = fnv1a_bytes(enc.as_bytes());
                push_token(tok_hash, &mut ring, &mut clause_len, &mut on_4gram);
            } else if matches!(
                ch,
                '\n' | '.' | '!' | '?' | ';' | '\u{3002}' | '\u{FF01}' | '\u{FF1F}' | '\u{FF1B}'
            ) && clause_len >= 4
            {
                clause_len = 0;
            }
        }
    }
    flush_word(&mut word_buf, &mut ring, &mut clause_len, &mut on_4gram);
}

#[inline]
fn is_symbolic_operator(ch: char) -> bool {
    matches!(
        ch,
        '+' | '-' | '*' | '/' | '^' | '&' | '|' | '~' | '=' | '%' | '<' | '>'
    )
}

/// Returns `true` for numeric/hex tokens prefixed with `0x`/`0X`/`0b`/`0B`/`0o`/`0O` (followed
/// by valid digits) or pure hex/decimal tokens containing at least one ASCII digit (`0-9`).
/// Plain English words composed of letters `a-f` (e.g. `cafe`, `facade`, `beef`) return `false`.
pub(crate) fn is_numeric_or_hex_token(tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        return !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_hexdigit() || b == b'_')
            && rest.bytes().any(|b| b.is_ascii_hexdigit());
    }
    if let Some(rest) = tok.strip_prefix("0b").or_else(|| tok.strip_prefix("0B")) {
        return !rest.is_empty()
            && rest.bytes().all(|b| matches!(b, b'0' | b'1' | b'_'))
            && rest.bytes().any(|b| matches!(b, b'0' | b'1'));
    }
    if let Some(rest) = tok.strip_prefix("0o").or_else(|| tok.strip_prefix("0O")) {
        return !rest.is_empty()
            && rest.bytes().all(|b| matches!(b, b'0'..=b'7' | b'_'))
            && rest.bytes().any(|b| matches!(b, b'0'..=b'7'));
    }
    let mut has_digit = false;
    for b in tok.bytes() {
        if b.is_ascii_digit() {
            has_digit = true;
        } else if !b.is_ascii_hexdigit() && b != b'_' {
            return false;
        }
    }
    has_digit
}

/// Computes S2 symbolic/numeric density (`symbolic_chars / non_whitespace_chars`) for a window.
pub(crate) fn compute_symbolic_density(window: &str) -> f32 {
    let mut non_ws_chars = 0usize;
    let mut symbolic_chars = 0usize;
    let mut token_buf = String::with_capacity(32);
    let mut token_chars = 0usize;

    let flush_token =
        |token_buf: &mut String, token_chars: &mut usize, symbolic_chars: &mut usize| {
            if *token_chars > 0 {
                if is_numeric_or_hex_token(token_buf) {
                    *symbolic_chars += *token_chars;
                }
                token_buf.clear();
                *token_chars = 0;
            }
        };

    for ch in window.chars() {
        if ch.is_whitespace() {
            flush_token(&mut token_buf, &mut token_chars, &mut symbolic_chars);
            continue;
        }
        non_ws_chars += 1;
        if ch.is_alphanumeric() || ch == '_' {
            token_buf.push(ch);
            token_chars += 1;
        } else {
            flush_token(&mut token_buf, &mut token_chars, &mut symbolic_chars);
            if is_symbolic_operator(ch) {
                symbolic_chars += 1;
            }
        }
    }
    flush_token(&mut token_buf, &mut token_chars, &mut symbolic_chars);

    if non_ws_chars == 0 {
        0.0
    } else {
        (symbolic_chars as f32 / non_ws_chars as f32).clamp(0.0, 1.0)
    }
}

/// Computes S5 backtracking & mental-simulation churn rate (domain-agnostic discourse self-reversals
/// plus excessive inline step-arrow chains per 1,000 Unicode chars) in a single O(N) pass.
pub(crate) fn compute_backtrack_per_kchars(window: &str) -> f32 {
    let mut total_chars = 0usize;
    let mut arrow_count = 0usize;
    let mut score = 0.0f32;
    let mut prev_word = String::with_capacity(24);
    let mut cur_word = String::with_capacity(24);
    let mut prev_ch: Option<char> = None;

    let score_word = |word: &str, prev: &str, trailing_ch: Option<char>, score: &mut f32| {
        if word.is_empty() {
            return;
        }
        let is_single_reversal = matches!(
            word,
            "wait" | "actually" | "hmm" | "hmmm" | "oops" | "argh" | "ugh" | "nope" | "nevermind"
        );
        let is_punctuated_no = word == "no"
            && matches!(trailing_ch, Some(',' | '!' | '.' | '-' | '\u{2014}' | '\u{2013}' | ':'));
        let is_bigram_reversal = matches!(
            (prev, word),
            ("hold", "on")
                | ("what", "if")
                | ("scratch", "that")
                | ("oh", "wait")
                | ("try", "again")
                | ("me", "trace")
                | ("lets", "trace")
                | ("let's", "trace")
                | ("me", "recheck")
                | ("double", "check")
        );
        if is_single_reversal || is_punctuated_no || is_bigram_reversal {
            *score += 1.0;
        }
    };

    for ch in window.chars() {
        total_chars += 1;
        if ch == '\u{2192}' || (ch == '>' && matches!(prev_ch, Some('-' | '='))) {
            arrow_count += 1;
        }
        if ch.is_ascii_alphabetic() || ch == '\'' {
            cur_word.push(ch.to_ascii_lowercase());
        } else {
            if !cur_word.is_empty() {
                score_word(&cur_word, &prev_word, Some(ch), &mut score);
                prev_word.clear();
                prev_word.push_str(&cur_word);
                cur_word.clear();
            } else if matches!(ch, '\n' | '.' | '!' | '?') {
                prev_word.clear();
            }
        }
        prev_ch = Some(ch);
    }
    if !cur_word.is_empty() {
        score_word(&cur_word, &prev_word, None, &mut score);
    }

    // Normal technical prose may contain 1-2 arrows per 512-char window; sustained step-by-step
    // mental execution chains (`a -> b -> c -> d -> e`) produce dense arrow runs.
    if arrow_count > 2 {
        score += ((arrow_count - 2) as f32) * 0.5;
    }

    if total_chars == 0 {
        0.0
    } else {
        (score * 1000.0) / (total_chars as f32)
    }
}

#[cfg(test)]
#[path = "reasoning_spin_tests.rs"]
mod tests;
