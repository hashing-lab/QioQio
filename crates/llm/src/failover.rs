use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use qioqio_core::{CoreError, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream};

/// Default TTL for persisted cross-process key cooldown entries (5 minutes).
pub const DEFAULT_KEY_COOLDOWN_TTL: Duration = Duration::from_secs(300);

/// Hard upper bound for persisted cross-process key cooldown TTL (10 minutes) so no key is
/// ever locked out across restarts for an hour.
pub const MAX_KEY_COOLDOWN_TTL: Duration = Duration::from_secs(600);

const COOLDOWN_FILE_VERSION: u32 = 1;
static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Minimal pure-Rust FIPS 180-4 SHA-256 returning lowercase 64-char hex.
fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Computes a stable, non-secret SHA-256 hex prefix identifying a `(base_url, model, api_key)`
/// tier target so cross-process cooldown files never store raw API keys on disk.
pub fn key_cooldown_fingerprint(base_url: &str, model: &str, api_key: Option<&str>) -> String {
    let norm_url = base_url.trim().trim_end_matches('/');
    let norm_model = model.trim();
    let norm_key = api_key.map(str::trim).unwrap_or("");
    let material = format!("{norm_url}\0{norm_model}\0{norm_key}");
    let full = sha256_hex(material.as_bytes());
    full[..24].to_owned()
}

/// One persisted cooldown entry keyed by non-secret fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyCooldownEntry {
    pub expires_at_ms: u64,
    pub recorded_at_ms: u64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedCooldownFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, KeyCooldownEntry>,
}

/// Opt-in atomic cross-process key cooldown store.
///
/// Only stores non-secret SHA-256 fingerprints + bounded expiration timestamps (`<= 10 min`).
/// Missing or corrupt files are handled tolerantly without aborting LLM calls.
#[derive(Debug)]
pub struct KeyCooldownStore {
    path: PathBuf,
    ttl: Duration,
    io_lock: Mutex<()>,
}

impl KeyCooldownStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            ttl: DEFAULT_KEY_COOLDOWN_TTL,
            io_lock: Mutex::new(()),
        }
    }

    /// Overrides the persisted cooldown TTL, clamped to [`MAX_KEY_COOLDOWN_TTL`] (10 minutes).
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl.min(MAX_KEY_COOLDOWN_TTL);
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    fn read_tolerant(&self, now_ms: u64) -> BTreeMap<String, KeyCooldownEntry> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
            Err(err) => {
                tracing::warn!(
                    path = %self.path.display(),
                    error = %err,
                    "key_cooldown_store: failed to read cooldown file; ignoring"
                );
                return BTreeMap::new();
            }
        };
        let parsed: PersistedCooldownFile = match serde_json::from_str(&raw) {
            Ok(doc) => doc,
            Err(err) => {
                tracing::warn!(
                    path = %self.path.display(),
                    error = %err,
                    "key_cooldown_store: corrupt cooldown file; starting clean"
                );
                return BTreeMap::new();
            }
        };
        let max_ttl_ms = u64::try_from(MAX_KEY_COOLDOWN_TTL.as_millis()).unwrap_or(600_000);
        let max_allowed_expiry = now_ms.saturating_add(max_ttl_ms);
        parsed
            .entries
            .into_iter()
            .filter_map(|(k, mut entry)| {
                if k.trim().is_empty() || entry.expires_at_ms <= now_ms {
                    return None;
                }
                if entry.expires_at_ms > max_allowed_expiry {
                    entry.expires_at_ms = max_allowed_expiry;
                }
                Some((k, entry))
            })
            .collect()
    }

    fn write_atomic(&self, entries: &BTreeMap<String, KeyCooldownEntry>) {
        let Some(parent) = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| Some(Path::new(".")))
        else {
            return;
        };
        if let Err(err) = fs::create_dir_all(parent) {
            tracing::warn!(
                path = %self.path.display(),
                error = %err,
                "key_cooldown_store: failed to create parent directory"
            );
            return;
        }
        let doc = PersistedCooldownFile {
            version: COOLDOWN_FILE_VERSION,
            entries: entries.clone(),
        };
        let Ok(payload) = serde_json::to_vec_pretty(&doc) else {
            return;
        };
        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("key_cooldown.json");
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp_path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, &self.path)?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            tracing::warn!(
                path = %self.path.display(),
                error = %err,
                "key_cooldown_store: atomic write failed"
            );
        }
    }

    /// Loads all currently active (non-expired) cooldown entries.
    pub fn load_active(&self) -> BTreeMap<String, KeyCooldownEntry> {
        let _guard = self.io_lock.lock().ok();
        self.read_tolerant(current_epoch_ms())
    }

    /// Atomically persists a bounded cooldown for `fingerprint`.
    pub fn record_cooldown(&self, fingerprint: &str, duration: Duration, reason: &str) {
        let effective = duration.min(self.ttl).min(MAX_KEY_COOLDOWN_TTL);
        if fingerprint.trim().is_empty() || effective.is_zero() {
            return;
        }
        let _guard = self.io_lock.lock().ok();
        let now_ms = current_epoch_ms();
        let mut entries = self.read_tolerant(now_ms);
        let dur_ms = u64::try_from(effective.as_millis()).unwrap_or(u64::MAX).max(1);
        entries.insert(
            fingerprint.to_owned(),
            KeyCooldownEntry {
                expires_at_ms: now_ms.saturating_add(dur_ms),
                recorded_at_ms: now_ms,
                reason: reason.to_owned(),
            },
        );
        self.write_atomic(&entries);
    }

    /// Clears a persisted cooldown entry when a probe against `fingerprint` succeeds.
    pub fn clear_cooldown(&self, fingerprint: &str) {
        if fingerprint.trim().is_empty() || !self.path.exists() {
            return;
        }
        let _guard = self.io_lock.lock().ok();
        let now_ms = current_epoch_ms();
        let mut entries = self.read_tolerant(now_ms);
        if entries.remove(fingerprint).is_some() {
            self.write_atomic(&entries);
        }
    }
}

/// One candidate entry in [`FailoverProviderPool`].
#[derive(Clone)]
pub struct FailoverTarget {
    pub provider: Arc<dyn LlmProvider>,
    pub model_override: Option<String>,
    pub cooldown_key: Option<String>,
    /// Logical `(endpoint, model)` identity excluding API key, used by refusal degradation to
    /// skip sibling API keys of the same refusing model and jump straight to the next model.
    pub model_group_key: Option<String>,
}

impl FailoverTarget {
    pub fn new(provider: Arc<dyn LlmProvider>) -> Self {
        Self {
            provider,
            model_override: None,
            cooldown_key: None,
            model_group_key: None,
        }
    }

    pub fn with_model_override(mut self, model: impl Into<String>) -> Self {
        self.model_override = Some(model.into());
        self
    }

    /// Attaches a stable non-secret fingerprint key used when persisting cross-process
    /// cooldowns via [`KeyCooldownStore`].
    pub fn with_cooldown_key(mut self, key: impl Into<String>) -> Self {
        self.cooldown_key = Some(key.into());
        self
    }

    /// Attaches a logical model-group identifier (excluding API key) so refusal degradation
    /// skips sibling keys pointing at the exact same model.
    pub fn with_model_group_key(mut self, key: impl Into<String>) -> Self {
        self.model_group_key = Some(key.into());
        self
    }

    pub(crate) fn resolved_model_group_key(&self, request_model: &str) -> String {
        if let Some(key) = self.model_group_key.as_deref()
            && !key.trim().is_empty()
        {
            return key.to_owned();
        }
        format!(
            "{}::{}",
            self.provider.provider_id(),
            self.model_override.as_deref().unwrap_or(request_model)
        )
    }

    pub(crate) fn display_model(&self, request_model: &str) -> String {
        self.model_override
            .clone()
            .unwrap_or_else(|| request_model.to_owned())
    }
}

/// Configuration for [`FailoverProviderPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FailoverConfig {
    pub cooldown: Duration,
    pub fail_over_on_all_model_errors: bool,
}

impl Default for FailoverConfig {
    fn default() -> Self {
        Self {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        }
    }
}

fn has_policy_error_tag(msg: &str) -> bool {
    msg.contains(crate::error::POLICY_ERROR_TAG)
        || msg.contains(crate::error::SOFT_REFUSAL_ERROR_TAG)
        || msg.contains(crate::error::REFUSAL_EXHAUSTED_TAG)
}

/// Classifies whether an error represents a transient provider/transport failure eligible
/// for failover and cooldown.
pub fn is_transient_error(err: &CoreError) -> bool {
    match err {
        CoreError::Cancelled
        | CoreError::BudgetExceeded(_)
        | CoreError::SafetyViolation(_)
        | CoreError::HookBlocked { .. }
        | CoreError::InvalidState(_) => false,
        CoreError::Io(_) => true,
        CoreError::Model(msg) => {
            if msg.contains("[permanent:")
                || msg.contains(crate::error::TIER_REJECTION_TAG_PREFIX)
                || has_policy_error_tag(msg)
                || msg.contains(crate::output_ceiling::OUTPUT_CEILING_ERROR_TAG)
            {
                return false;
            }
            if msg.contains("[transient:") {
                return true;
            }
            if crate::error::looks_like_explicit_rate_limit(msg) {
                return true;
            }
            if crate::error::looks_like_billing_exhaustion(msg) {
                return false;
            }
            let lower = msg.to_ascii_lowercase();
            lower.contains("429")
                || lower.contains("too many requests")
                || lower.contains("timeout")
                || lower.contains("timed out")
                || lower.contains("502")
                || lower.contains("503")
                || lower.contains("504")
                || lower.contains("529")
                || lower.contains("500")
                || lower.contains("overloaded")
                || lower.contains("connection")
                || lower.contains("temporarily unavailable")
        }
        _ => false,
    }
}

fn is_control_or_non_model_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Cancelled
            | CoreError::BudgetExceeded(_)
            | CoreError::SafetyViolation(_)
            | CoreError::HookBlocked { .. }
            | CoreError::InvalidState(_)
    )
}

/// Classifies whether an error was raised by the output-ceiling probe after exhausting its
/// same-node retries. It is a request-shape problem, never a node failure: the pool must not
/// cool the provider down or degrade to another model because of it.
pub fn is_output_ceiling_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => msg.contains(crate::output_ceiling::OUTPUT_CEILING_ERROR_TAG),
        _ => false,
    }
}

/// Classifies whether an error is a single-tier auth, balance/quota, or model-capability
/// rejection (`[tier:...]`), eligible for failover when tier-rejection failover is enabled.
pub fn is_tier_rejection_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => {
            if msg.contains("[permanent:")
                || msg.contains("[transient:")
                || has_policy_error_tag(msg)
                || msg.contains(crate::output_ceiling::OUTPUT_CEILING_ERROR_TAG)
            {
                return false;
            }
            if msg.contains(crate::error::TIER_REJECTION_TAG_PREFIX) {
                return true;
            }
            !crate::error::looks_like_explicit_rate_limit(msg)
                && crate::error::looks_like_billing_exhaustion(msg)
        }
        _ => false,
    }
}

/// Classifies whether an error is a hard auth/balance/quota tier rejection (`[tier:401]`,
/// `[tier:402]`, or `[tier:403]`) warranting an extended cooldown while sibling keys/tiers serve.
pub fn is_hard_auth_or_quota_tier_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => {
            if msg.contains("[permanent:")
                || msg.contains("[transient:")
                || has_policy_error_tag(msg)
                || msg.contains(crate::output_ceiling::OUTPUT_CEILING_ERROR_TAG)
            {
                return false;
            }
            if msg.contains("[tier:401]")
                || msg.contains("[tier:402]")
                || msg.contains("[tier:403]")
            {
                return true;
            }
            !msg.contains(crate::error::TIER_REJECTION_TAG_PREFIX)
                && !crate::error::looks_like_explicit_rate_limit(msg)
                && crate::error::looks_like_billing_exhaustion(msg)
        }
        _ => false,
    }
}

const MIN_HARD_TIER_REJECTION_COOLDOWN: Duration = Duration::from_secs(300);
const MAX_HARD_TIER_REJECTION_COOLDOWN: Duration = Duration::from_secs(900);

/// Classifies whether an error is a content-policy / sensitive-word / refusal rejection.
/// Like output-ceiling rejections, it is a prompt-payload/policy problem, not a node outage:
/// the pool must never cool the provider down globally because of it.
pub fn is_content_policy_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => has_policy_error_tag(msg),
        _ => false,
    }
}

/// Classifies whether an error indicates that refusal retry and cross-model degradation
/// exhausted all eligible candidates.
pub fn is_refusal_exhausted_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => msg.contains(crate::error::REFUSAL_EXHAUSTED_TAG),
        _ => false,
    }
}

/// Classifies whether an error represents an HTTP 429 / rate-limit failure.
pub fn is_rate_limit_error(err: &CoreError) -> bool {
    match err {
        CoreError::Model(msg) => {
            if msg.contains("[permanent:")
                || msg.contains(crate::error::TIER_REJECTION_TAG_PREFIX)
                || has_policy_error_tag(msg)
                || msg.contains(crate::output_ceiling::OUTPUT_CEILING_ERROR_TAG)
            {
                return false;
            }
            if msg.contains("[transient:429]") {
                return true;
            }
            if crate::error::looks_like_explicit_rate_limit(msg) {
                return true;
            }
            if crate::error::looks_like_billing_exhaustion(msg) {
                return false;
            }
            let lower = msg.to_ascii_lowercase();
            lower.contains("429") || lower.contains("too many requests")
        }
        _ => false,
    }
}

const DEFAULT_STEP_DOWN_DEBOUNCE: Duration = Duration::from_secs(5);
const DEFAULT_RECOVERY_WINDOW: Duration = Duration::from_secs(60);
const DEFAULT_RECOVERY_SUCCESSES: u32 = 6;

#[derive(Debug, Default)]
struct RateLimitAimdState {
    last_429_at: Option<Instant>,
    last_step_down_at: Option<Instant>,
    last_recovery_at: Option<Instant>,
    clean_successes_since_change: u32,
    throttle_steps: u32,
    next_retry_slot: Option<Instant>,
}

/// Thread-safe 429 / rate-limit telemetry shared between [`FailoverProviderPool`]
/// and downstream orchestrators (R7 serialization + AIMD adaptive concurrency).
#[derive(Debug, Default)]
pub struct RateLimitTracker {
    consecutive_429: AtomicU32,
    total_429: AtomicU64,
    aimd: Mutex<RateLimitAimdState>,
}

impl RateLimitTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a 429 / rate-limit observation, incrementing both consecutive and total counters
    /// and stepping down AIMD concurrency (debounced so simultaneous 429s step down once).
    pub fn observe_429(&self) {
        let mut cur = self.consecutive_429.load(Ordering::SeqCst);
        while let Err(next) = self.consecutive_429.compare_exchange_weak(
            cur,
            cur.saturating_add(1),
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            cur = next;
        }
        self.total_429.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut state) = self.aimd.lock() {
            let now = Instant::now();
            state.last_429_at = Some(now);
            state.clean_successes_since_change = 0;
            let debounced = state
                .last_step_down_at
                .is_some_and(|prev| now.saturating_duration_since(prev) < DEFAULT_STEP_DOWN_DEBOUNCE);
            if !debounced {
                state.throttle_steps = state.throttle_steps.saturating_add(1);
                state.last_step_down_at = Some(now);
            }
        }
    }

    /// Records a clean provider success: resets `consecutive_429` and credits AIMD recovery.
    pub fn observe_success(&self) {
        self.reset();
        if let Ok(mut state) = self.aimd.lock() {
            state.clean_successes_since_change =
                state.clean_successes_since_change.saturating_add(1);
            state.next_retry_slot = None;
        }
    }

    /// Resets `consecutive_429` to zero (e.g. after a successful response) while preserving
    /// the cumulative `total_429` counter.
    pub fn reset(&self) {
        self.consecutive_429.store(0, Ordering::SeqCst);
        if let Ok(mut state) = self.aimd.lock() {
            state.next_retry_slot = None;
        }
    }

    fn stagger_step(base: Duration) -> Duration {
        if base.is_zero() {
            return Duration::ZERO;
        }
        let quarter_ms = u64::try_from(base.as_millis() / 4).unwrap_or(750);
        Duration::from_millis(quarter_ms.clamp(1, 750))
    }

    /// Computes a staggered backoff delay coordinated across all concurrent callers sharing
    /// this tracker so simultaneous 429s spread out instead of stampeding the upstream.
    pub fn reserve_backoff_delay(&self, min_delay: Duration, max_delay: Duration) -> Duration {
        let max_delay = max_delay.max(min_delay);
        if max_delay.is_zero() {
            return Duration::ZERO;
        }
        let now = Instant::now();
        let min_target = now + min_delay;
        let max_target = now + max_delay;
        let stagger = Self::stagger_step(min_delay);

        let Ok(mut state) = self.aimd.lock() else {
            return min_delay.min(max_delay);
        };
        let slot = match state.next_retry_slot {
            Some(prev) if prev > now => min_target.max(prev + stagger).min(max_target),
            _ => min_target,
        };
        state.next_retry_slot = Some(slot);
        slot.saturating_duration_since(now)
    }

    /// Returns a bounded stagger delay for a newly arriving call while sibling callers on
    /// this tracker are actively backing off from consecutive 429s. Returns `Duration::ZERO`
    /// whenever the tracker is healthy or the backoff window has elapsed.
    pub fn active_pacing_delay(&self, stagger_base: Duration, max_delay: Duration) -> Duration {
        if self.consecutive_429() == 0 || max_delay.is_zero() {
            return Duration::ZERO;
        }
        let now = Instant::now();
        let max_target = now + max_delay;
        let stagger = Self::stagger_step(stagger_base);
        let Ok(mut state) = self.aimd.lock() else {
            return Duration::ZERO;
        };
        let Some(prev) = state.next_retry_slot else {
            return Duration::ZERO;
        };
        if prev <= now {
            state.next_retry_slot = None;
            return Duration::ZERO;
        }
        let slot = (prev + stagger).min(max_target);
        state.next_retry_slot = Some(slot);
        slot.saturating_duration_since(now)
    }

    pub fn consecutive_429(&self) -> u32 {
        self.consecutive_429.load(Ordering::SeqCst)
    }

    pub fn total_429(&self) -> u64 {
        self.total_429.load(Ordering::SeqCst)
    }

    /// Returns `true` when `threshold > 0` and `consecutive_429 >= threshold`.
    pub fn is_rate_limited(&self, threshold: u32) -> bool {
        threshold > 0 && self.consecutive_429() >= threshold
    }

    /// Returns the current AIMD throttle depth (0 = unthrottled).
    pub fn throttle_steps(&self) -> u32 {
        self.aimd
            .lock()
            .map(|s| s.throttle_steps)
            .unwrap_or(0)
    }

    /// Computes AIMD-adapted concurrency in `[1, base]`, gradually stepping back up by `+1`
    /// after sustained clean calls with zero 429s.
    pub fn adaptive_concurrency(&self, base: usize) -> usize {
        self.adaptive_concurrency_with_policy(
            base,
            DEFAULT_RECOVERY_WINDOW,
            DEFAULT_RECOVERY_SUCCESSES,
        )
    }

    /// Computes AIMD-adapted concurrency using explicit recovery thresholds.
    pub fn adaptive_concurrency_with_policy(
        &self,
        base: usize,
        recovery_window: Duration,
        recovery_successes: u32,
    ) -> usize {
        let base = base.max(1);
        if base == 1 {
            return 1;
        }
        let Ok(mut state) = self.aimd.lock() else {
            return base;
        };
        let max_steps = u32::try_from(base.saturating_sub(1)).unwrap_or(u32::MAX);
        if state.throttle_steps > max_steps {
            state.throttle_steps = max_steps;
        }
        if state.throttle_steps > 0 {
            let now = Instant::now();
            let last_mark = match (state.last_429_at, state.last_recovery_at) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let window_clear = last_mark
                .is_none_or(|t| now.saturating_duration_since(t) >= recovery_window);
            if window_clear && state.clean_successes_since_change >= recovery_successes {
                state.throttle_steps = state.throttle_steps.saturating_sub(1);
                state.clean_successes_since_change = 0;
                state.last_recovery_at = Some(now);
            }
        }
        base.saturating_sub(state.throttle_steps as usize).max(1)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TierHealthState {
    pub(crate) cooldown_until: Option<Instant>,
    pub(crate) last_failure_at: Option<Instant>,
    pub(crate) consecutive_failures: u32,
}

/// Priority-ordered multi-provider failover pool with per-provider cooldown tracking,
/// configurable consecutive-failure breaker threshold, automatic half-open recovery,
/// opt-in cross-process fail-open key cooldown persistence, and opt-in refusal retry &
/// cross-model degradation.
pub struct FailoverProviderPool {
    pub(crate) pool_id: String,
    pub(crate) targets: Arc<Vec<FailoverTarget>>,
    pub(crate) config: FailoverConfig,
    pub(crate) breaker_threshold: u32,
    pub(crate) fail_over_on_tier_rejection: bool,
    pub(crate) fail_open_on_all_cooldown: bool,
    pub(crate) rate_limit_max_retries: u32,
    pub(crate) rate_limit_initial_backoff: Duration,
    pub(crate) rate_limit_max_backoff: Duration,
    pub(crate) backoff_jitter_seq: AtomicU64,
    pub(crate) tier_states: Arc<Mutex<Vec<TierHealthState>>>,
    pub(crate) rate_limit_tracker: Arc<RateLimitTracker>,
    pub(crate) cooldown_store: Option<Arc<KeyCooldownStore>>,
    pub(crate) refusal_policy: Option<crate::refusal::RefusalPolicyConfig>,
    pub(crate) refusal_judge: Option<Arc<dyn LlmProvider>>,
    pub(crate) refusal_fallback_targets: Arc<Vec<FailoverTarget>>,
    pub(crate) refusal_metrics: Arc<crate::refusal::RefusalFallbackMetrics>,
}

impl FailoverProviderPool {
    pub fn new(
        pool_id: impl Into<String>,
        targets: Vec<FailoverTarget>,
        config: FailoverConfig,
    ) -> CoreResult<Self> {
        if targets.is_empty() {
            return Err(CoreError::InvalidState(
                "FailoverProviderPool requires at least one target".to_owned(),
            ));
        }
        let len = targets.len();
        Ok(Self {
            pool_id: pool_id.into(),
            targets: Arc::new(targets),
            config,
            breaker_threshold: 1,
            fail_over_on_tier_rejection: false,
            fail_open_on_all_cooldown: false,
            rate_limit_max_retries: 0,
            rate_limit_initial_backoff: Duration::from_millis(1_500),
            rate_limit_max_backoff: Duration::from_secs(30),
            backoff_jitter_seq: AtomicU64::new(0),
            tier_states: Arc::new(Mutex::new(vec![TierHealthState::default(); len])),
            rate_limit_tracker: Arc::new(RateLimitTracker::new()),
            cooldown_store: None,
            refusal_policy: None,
            refusal_judge: None,
            refusal_fallback_targets: Arc::new(Vec::new()),
            refusal_metrics: Arc::new(crate::refusal::RefusalFallbackMetrics::new()),
        })
    }

    pub fn from_providers(
        pool_id: impl Into<String>,
        providers: Vec<Arc<dyn LlmProvider>>,
        config: FailoverConfig,
    ) -> CoreResult<Self> {
        let targets = providers.into_iter().map(FailoverTarget::new).collect();
        Self::new(pool_id, targets, config)
    }

    /// Sets how many consecutive eligible failures trip a tier's cooldown circuit breaker.
    /// Defaults to `1`. Values `< 1` are clamped to `1`.
    pub fn with_breaker_threshold(mut self, threshold: u32) -> Self {
        self.breaker_threshold = threshold.max(1);
        self
    }

    /// Enables failover on single-tier auth/quota/compatibility rejections (`[tier:...]`,
    /// e.g. HTTP 401/402/403 or thinking-parameter 400).
    pub fn with_fail_over_on_tier_rejection(mut self, enabled: bool) -> Self {
        self.fail_over_on_tier_rejection = enabled;
        self
    }

    /// Attaches an opt-in cross-process [`KeyCooldownStore`] and enables the fail-open
    /// invariant so when every candidate target is cooled down (in-memory or via persisted file),
    /// the pool probes the earliest-expiring / least-recently-failed target instead of deadlocking.
    pub fn with_key_cooldown_store(mut self, store: Arc<KeyCooldownStore>) -> Self {
        self.cooldown_store = Some(store);
        self.fail_open_on_all_cooldown = true;
        self
    }

    /// Explicitly configures fail-open probing when all targets in the pool are cooled down.
    pub fn with_fail_open_on_all_cooldown(mut self, enabled: bool) -> Self {
        self.fail_open_on_all_cooldown = enabled;
        self
    }

    /// Attaches an externally shared [`RateLimitTracker`] to this failover pool.
    pub fn with_rate_limit_tracker(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limit_tracker = tracker;
        self
    }

    /// Configures jittered exponential backoff retries when all healthy tiers fail with
    /// HTTP 429 / rate-limit errors, avoiding premature session abort or circuit-breaker trips.
    pub fn with_rate_limit_backoff(
        mut self,
        max_retries: u32,
        initial_backoff: Duration,
        max_backoff: Duration,
    ) -> Self {
        self.rate_limit_max_retries = max_retries;
        self.rate_limit_initial_backoff = initial_backoff;
        self.rate_limit_max_backoff = max_backoff.max(initial_backoff);
        self
    }

    pub(crate) fn rate_limit_backoff_for(&self, retry_attempt: u32) -> Duration {
        self.rate_limit_backoff_with_hint(retry_attempt, None, true)
    }

    fn rate_limit_backoff_with_hint(
        &self,
        retry_attempt: u32,
        retry_after: Option<Duration>,
        any_rate_limited: bool,
    ) -> Duration {
        if self.rate_limit_initial_backoff.is_zero() && retry_after.is_none() {
            return Duration::ZERO;
        }
        let mult = 1u32.checked_shl(retry_attempt.min(6)).unwrap_or(64);
        let base = self
            .rate_limit_initial_backoff
            .saturating_mul(mult)
            .min(self.rate_limit_max_backoff);
        // Low-overhead jitter (0..=25%) to de-synchronize concurrent callers.
        let seq = self.backoff_jitter_seq.fetch_add(1, Ordering::Relaxed);
        let jitter_pct =
            ((seq.wrapping_add(self.rate_limit_tracker.total_429()).wrapping_add(u64::from(retry_attempt))) % 6)
                * 5;
        let base_ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
        let jitter_ms = base_ms.saturating_mul(jitter_pct) / 100;
        let jittered = Duration::from_millis(base_ms.saturating_add(jitter_ms))
            .min(self.rate_limit_max_backoff);
        let desired = retry_after
            .map_or(jittered, |ra| jittered.max(ra))
            .min(self.rate_limit_max_backoff);
        if any_rate_limited {
            self.rate_limit_tracker
                .reserve_backoff_delay(desired, self.rate_limit_max_backoff)
        } else {
            desired
        }
    }

    /// Returns a handle to the [`RateLimitTracker`] updated by this pool.
    pub fn rate_limit_tracker(&self) -> Arc<RateLimitTracker> {
        Arc::clone(&self.rate_limit_tracker)
    }

    /// Enables refusal detection, same-model retry, and cross-model degradation on this pool.
    ///
    /// Refusal recovery is stateless across requests and never cools down healthy nodes.
    pub fn with_refusal_policy(mut self, policy: crate::refusal::RefusalPolicyConfig) -> Self {
        self.refusal_policy = Some(policy);
        self
    }

    /// Attaches a dedicated non-recursive AI Judge provider used for soft-refusal verification.
    pub fn with_refusal_judge(mut self, judge: Arc<dyn LlmProvider>) -> Self {
        self.refusal_judge = Some(judge);
        self
    }

    /// Configures dedicated refusal-only fallback targets tried first when a model refuses
    /// (before falling back to remaining distinct-model targets in the main failover pool).
    pub fn with_refusal_fallback_targets(mut self, targets: Vec<FailoverTarget>) -> Self {
        self.refusal_fallback_targets = Arc::new(targets);
        self
    }

    /// Returns a handle to the atomic refusal-recovery telemetry counters for this pool.
    pub fn refusal_metrics(&self) -> Arc<crate::refusal::RefusalFallbackMetrics> {
        Arc::clone(&self.refusal_metrics)
    }

    pub(crate) fn has_cross_model_refusal_fallbacks(&self, request_model: &str) -> bool {
        if !self.refusal_fallback_targets.is_empty() {
            return true;
        }
        let mut distinct = std::collections::HashSet::new();
        for target in self.targets.iter() {
            distinct.insert(target.resolved_model_group_key(request_model));
            if distinct.len() > 1 {
                return true;
            }
        }
        false
    }

    pub(crate) fn active_refusal_policy(
        &self,
        request_model: &str,
    ) -> Option<crate::refusal::RefusalPolicyConfig> {
        if crate::refusal::is_refusal_check_suppressed() {
            return None;
        }
        let mut policy = self.refusal_policy.as_ref().filter(|p| p.is_active())?.clone();
        if crate::refusal::is_same_model_refusal_retry_suppressed() {
            policy.same_model_retries = 0;
            if !self.has_cross_model_refusal_fallbacks(request_model) {
                return None;
            }
        }
        Some(policy)
    }

    pub fn config(&self) -> FailoverConfig {
        self.config
    }

    pub fn breaker_threshold(&self) -> u32 {
        self.breaker_threshold
    }

    pub fn targets(&self) -> &[FailoverTarget] {
        &self.targets
    }

    pub(crate) fn cooldown_key_for(&self, index: usize) -> Option<String> {
        let target = self.targets.get(index)?;
        Some(target.cooldown_key.clone().unwrap_or_else(|| {
            key_cooldown_fingerprint(
                &self.pool_id,
                target.model_override.as_deref().unwrap_or(""),
                Some(target.provider.provider_id()),
            )
        }))
    }

    pub fn is_in_cooldown(&self, index: usize) -> bool {
        self.cooldown_remaining(index).is_some()
    }

    pub fn cooldown_remaining(&self, index: usize) -> Option<Duration> {
        let now = Instant::now();
        let in_mem = self
            .tier_states
            .lock()
            .ok()
            .and_then(|guard| guard.get(index).and_then(|s| s.cooldown_until))
            .and_then(|until| until.checked_duration_since(now))
            .filter(|d| !d.is_zero());

        let persisted = self.cooldown_store.as_ref().and_then(|store| {
            let key = self.cooldown_key_for(index)?;
            let now_ms = current_epoch_ms();
            let active = store.load_active();
            let entry = active.get(&key)?;
            let rem_ms = entry.expires_at_ms.saturating_sub(now_ms);
            (rem_ms > 0).then(|| Duration::from_millis(rem_ms))
        });

        match (in_mem, persisted) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn consecutive_failures(&self, index: usize) -> u32 {
        self.tier_states
            .lock()
            .ok()
            .and_then(|guard| guard.get(index).map(|s| s.consecutive_failures))
            .unwrap_or(0)
    }

    pub(crate) fn candidate_indices(&self) -> CoreResult<Vec<usize>> {
        let persisted = self
            .cooldown_store
            .as_ref()
            .map(|store| store.load_active())
            .unwrap_or_default();
        let now = Instant::now();
        let now_ms = current_epoch_ms();
        let mut guard = self.tier_states.lock().map_err(|_| {
            CoreError::InvalidState("failover tier_states mutex poisoned".to_owned())
        })?;
        let mut candidates = Vec::with_capacity(self.targets.len());
        // Track (remaining_cooldown, last_failed_order_ms, idx) for fail-open selection.
        let mut cooled: Vec<(Duration, u64, usize)> = Vec::new();
        for (idx, slot) in guard.iter_mut().enumerate() {
            let in_mem_rem = match slot.cooldown_until {
                Some(until) if now < until => Some(until.saturating_duration_since(now)),
                Some(_) => {
                    slot.cooldown_until = None;
                    // Half-open probe: one failure re-opens cooldown; success resets to 0.
                    slot.consecutive_failures = self.breaker_threshold.saturating_sub(1);
                    None
                }
                None => None,
            };
            let persisted_entry = self
                .cooldown_store
                .as_ref()
                .and_then(|_| self.cooldown_key_for(idx))
                .and_then(|k| persisted.get(&k));
            let persisted_rem = persisted_entry.and_then(|entry| {
                let rem_ms = entry.expires_at_ms.saturating_sub(now_ms);
                (rem_ms > 0).then(|| Duration::from_millis(rem_ms))
            });

            let effective_rem = match (in_mem_rem, persisted_rem) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if let Some(rem) = effective_rem {
                let last_failed_ms = persisted_entry
                    .map(|e| e.recorded_at_ms)
                    .or_else(|| {
                        slot.last_failure_at.map(|inst| {
                            let age_ms = u64::try_from(
                                now.saturating_duration_since(inst).as_millis(),
                            )
                            .unwrap_or(0);
                            now_ms.saturating_sub(age_ms)
                        })
                    })
                    .unwrap_or(u64::MAX);
                cooled.push((rem, last_failed_ms, idx));
            } else {
                candidates.push(idx);
            }
        }
        if candidates.is_empty() && self.fail_open_on_all_cooldown && !cooled.is_empty() {
            cooled.sort_by_key(|&(rem, last_failed_ms, idx)| (rem, last_failed_ms, idx));
            let (rem, _, best_idx) = cooled[0];
            tracing::warn!(
                pool = %self.pool_id,
                target_idx = best_idx,
                remaining_ms = rem.as_millis() as u64,
                "failover_pool: all targets cooled down; failing open to probe earliest-expiring target"
            );
            candidates.push(best_idx);
        }
        Ok(candidates)
    }

    pub(crate) fn record_success(&self, idx: usize) {
        if let Ok(mut guard) = self.tier_states.lock()
            && let Some(slot) = guard.get_mut(idx)
        {
            slot.consecutive_failures = 0;
            slot.cooldown_until = None;
        }
        if let Some(store) = &self.cooldown_store
            && let Some(key) = self.cooldown_key_for(idx)
        {
            store.clear_cooldown(&key);
        }
    }

    pub(crate) fn effective_failure_cooldown(&self, hard_tier_rejection: bool) -> Duration {
        if self.config.cooldown.is_zero() {
            return Duration::ZERO;
        }
        if hard_tier_rejection && self.config.cooldown >= Duration::from_secs(1) {
            self.config
                .cooldown
                .saturating_mul(5)
                .max(MIN_HARD_TIER_REJECTION_COOLDOWN)
                .min(MAX_HARD_TIER_REJECTION_COOLDOWN)
        } else {
            self.config.cooldown
        }
    }

    pub(crate) fn record_failure(&self, idx: usize, hard_tier_rejection: bool) {
        let mut tripped_cooldown: Option<Duration> = None;
        if let Ok(mut guard) = self.tier_states.lock()
            && let Some(slot) = guard.get_mut(idx)
        {
            let now = Instant::now();
            slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
            slot.last_failure_at = Some(now);
            let cooldown = self.effective_failure_cooldown(hard_tier_rejection);
            if slot.consecutive_failures >= self.breaker_threshold && !cooldown.is_zero() {
                slot.cooldown_until = Some(now + cooldown);
                tripped_cooldown = Some(cooldown);
            }
        }
        if let Some(cooldown) = tripped_cooldown
            && let Some(store) = &self.cooldown_store
            && let Some(key) = self.cooldown_key_for(idx)
        {
            let reason = if hard_tier_rejection {
                "hard_tier_rejection"
            } else {
                "transient_failure"
            };
            store.record_cooldown(&key, cooldown, reason);
        }
    }

    pub(crate) fn should_failover(&self, err: &CoreError) -> bool {
        if is_control_or_non_model_error(err)
            || is_output_ceiling_error(err)
            || is_content_policy_error(err)
        {
            return false;
        }
        if is_transient_error(err) {
            return true;
        }
        if self.fail_over_on_tier_rejection && is_tier_rejection_error(err) {
            return true;
        }
        self.config.fail_over_on_all_model_errors && matches!(err, CoreError::Model(_))
    }

    pub(crate) fn prepare_request(request: &LlmRequest, target: &FailoverTarget) -> LlmRequest {
        let mut req = request.clone();
        if let Some(model_override) = &target.model_override {
            req.model = model_override.clone();
        }
        req
    }
}

#[async_trait]
impl LlmProvider for FailoverProviderPool {
    fn provider_id(&self) -> &str {
        &self.pool_id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        if let Some(policy) = self.active_refusal_policy(&request.model) {
            return self.complete_with_refusal_recovery(request, policy).await;
        }
        let mut last_failures = Vec::new();
        for retry_attempt in 0..=self.rate_limit_max_retries {
            if retry_attempt == 0
                && self.targets.len() == 1
                && self.rate_limit_max_retries > 0
                && self.rate_limit_tracker.consecutive_429() > 0
            {
                let pace = self.rate_limit_tracker.active_pacing_delay(
                    self.rate_limit_initial_backoff,
                    self.rate_limit_max_backoff,
                );
                if !pace.is_zero() {
                    tracing::debug!(
                        pool = %self.pool_id,
                        pace_ms = pace.as_millis() as u64,
                        "rate_limit_pacing: staggering complete() behind active 429 backoff window"
                    );
                    tokio::time::sleep(pace).await;
                }
            }
            let candidates = self.candidate_indices()?;
            if candidates.is_empty() {
                return Err(CoreError::Model(format!(
                    "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                    self.targets.len(),
                    self.pool_id
                )));
            }

            let mut failures = Vec::new();
            let mut failed_indices: Vec<(usize, bool)> = Vec::new();
            let mut all_transient_retryable = true;
            let mut any_rate_limited = false;
            let mut max_retry_after: Option<Duration> = None;
            for idx in candidates {
                let target = &self.targets[idx];
                let req = Self::prepare_request(&request, target);
                match target.provider.complete(req).await {
                    Ok(resp) => {
                        for (failed_idx, hard_tier) in &failed_indices {
                            self.record_failure(*failed_idx, *hard_tier);
                        }
                        self.record_success(idx);
                        self.rate_limit_tracker.observe_success();
                        return Ok(resp);
                    }
                    Err(err) => {
                        let rl = is_rate_limit_error(&err);
                        if rl {
                            self.rate_limit_tracker.observe_429();
                            any_rate_limited = true;
                        }
                        if !is_transient_error(&err) {
                            all_transient_retryable = false;
                        }
                        if let Some(ra) = crate::error::parse_retry_after_hint(&err) {
                            max_retry_after =
                                Some(max_retry_after.map_or(ra, |prev| prev.max(ra)));
                        }
                        if !self.should_failover(&err) {
                            return Err(err);
                        }
                        failed_indices.push((idx, is_hard_auth_or_quota_tier_error(&err)));
                        failures.push(format!("{}: {err}", target.provider.provider_id()));
                    }
                }
            }

            if all_transient_retryable
                && !failed_indices.is_empty()
                && retry_attempt < self.rate_limit_max_retries
            {
                let delay =
                    self.rate_limit_backoff_with_hint(retry_attempt, max_retry_after, any_rate_limited);
                tracing::warn!(
                    pool = %self.pool_id,
                    retry = retry_attempt + 1,
                    max_retries = self.rate_limit_max_retries,
                    delay_ms = delay.as_millis() as u64,
                    retry_after_ms = max_retry_after.map(|d| d.as_millis() as u64),
                    reason = if any_rate_limited {
                        "429"
                    } else {
                        "transient_5xx_or_network"
                    },
                    "transient_backoff: retrying complete() after transient upstream failure"
                );
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                last_failures = failures;
                continue;
            }

            for (idx, hard_tier) in failed_indices {
                self.record_failure(idx, hard_tier);
            }
            last_failures = failures;
            break;
        }

        Err(CoreError::Model(format!(
            "[transient:exhausted] all healthy providers in failover pool '{}' failed: {}",
            self.pool_id,
            last_failures.join("; ")
        )))
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        if let Some(policy) = self.active_refusal_policy(&request.model) {
            return self.stream_with_refusal_recovery(request, policy).await;
        }
        let mut last_failures = Vec::new();
        for retry_attempt in 0..=self.rate_limit_max_retries {
            if retry_attempt == 0
                && self.targets.len() == 1
                && self.rate_limit_max_retries > 0
                && self.rate_limit_tracker.consecutive_429() > 0
            {
                let pace = self.rate_limit_tracker.active_pacing_delay(
                    self.rate_limit_initial_backoff,
                    self.rate_limit_max_backoff,
                );
                if !pace.is_zero() {
                    tracing::debug!(
                        pool = %self.pool_id,
                        pace_ms = pace.as_millis() as u64,
                        "rate_limit_pacing: staggering stream() behind active 429 backoff window"
                    );
                    tokio::time::sleep(pace).await;
                }
            }
            let candidates = self.candidate_indices()?;
            if candidates.is_empty() {
                return Err(CoreError::Model(format!(
                    "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                    self.targets.len(),
                    self.pool_id
                )));
            }

            let mut failures = Vec::new();
            let mut failed_indices: Vec<(usize, bool)> = Vec::new();
            let mut all_transient_retryable = true;
            let mut any_rate_limited = false;
            let mut max_retry_after: Option<Duration> = None;
            let candidate_count = candidates.len();
            let has_transient_retry = retry_attempt < self.rate_limit_max_retries;
            for (pos, idx) in candidates.into_iter().enumerate() {
                let has_backup_candidate = pos + 1 < candidate_count;
                let target = &self.targets[idx];
                let req = Self::prepare_request(&request, target);
                match target.provider.stream(req).await {
                    Ok(mut inner_rx) => match inner_rx.recv().await {
                        Some(Ok(first_chunk)) => {
                            for (failed_idx, hard_tier) in &failed_indices {
                                self.record_failure(*failed_idx, *hard_tier);
                            }
                            self.record_success(idx);
                            self.rate_limit_tracker.observe_success();
                            let (tx, rx) = tokio::sync::mpsc::channel(64);
                            if self.rate_limit_max_retries > 0 {
                                let retry_ctx =
                                    crate::failover_stream_retry::MidStreamRetryContext::from_pool(
                                        self,
                                    );
                                tokio::spawn(
                                    crate::failover_stream_retry::forward_stream_with_mid_stream_retry(
                                        retry_ctx,
                                        request,
                                        idx,
                                        inner_rx,
                                        first_chunk,
                                        retry_attempt,
                                        tx,
                                    ),
                                );
                            } else {
                                // Zero-retry pools forward mid-stream errors directly without failover.
                                let tracker = Arc::clone(&self.rate_limit_tracker);
                                tokio::spawn(async move {
                                    let mut item = Ok(first_chunk);
                                    loop {
                                        if let Err(err) = &item
                                            && is_rate_limit_error(err)
                                        {
                                            tracker.observe_429();
                                        }
                                        let terminal = matches!(
                                            &item,
                                            Ok(qioqio_core::LlmStreamChunk::Done(_))
                                        );
                                        if tx.send(item).await.is_err() || terminal {
                                            break;
                                        }
                                        item = tokio::select! {
                                            biased;
                                            _ = tx.closed() => break,
                                            next = inner_rx.recv() => match next {
                                                Some(next) => next,
                                                None => break,
                                            },
                                        };
                                    }
                                });
                            }
                            return Ok(rx);
                        }
                        Some(Err(err)) => {
                            let rl = is_rate_limit_error(&err);
                            if rl {
                                self.rate_limit_tracker.observe_429();
                                any_rate_limited = true;
                            }
                            if !is_transient_error(&err) {
                                all_transient_retryable = false;
                            }
                            if let Some(ra) = crate::error::parse_retry_after_hint(&err) {
                                max_retry_after =
                                    Some(max_retry_after.map_or(ra, |prev| prev.max(ra)));
                            }
                            if !self.should_failover(&err) {
                                return Err(err);
                            }
                            failed_indices.push((idx, is_hard_auth_or_quota_tier_error(&err)));
                            failures.push(format!("{}: {err}", target.provider.provider_id()));
                        }
                        None => {
                            if !has_backup_candidate
                                && !has_transient_retry
                                && failed_indices.is_empty()
                            {
                                self.record_success(idx);
                                self.rate_limit_tracker.observe_success();
                                let (_tx, empty_rx) = tokio::sync::mpsc::channel(1);
                                return Ok(empty_rx);
                            }
                            let err = qioqio_core::CoreError::Model(format!(
                                "[transient:network] {}: stream closed immediately before emitting any chunk",
                                target.provider.provider_id()
                            ));
                            failed_indices.push((idx, false));
                            failures.push(err.to_string());
                        }
                    },
                    Err(err) => {
                        let rl = is_rate_limit_error(&err);
                        if rl {
                            self.rate_limit_tracker.observe_429();
                            any_rate_limited = true;
                        }
                        if !is_transient_error(&err) {
                            all_transient_retryable = false;
                        }
                        if let Some(ra) = crate::error::parse_retry_after_hint(&err) {
                            max_retry_after =
                                Some(max_retry_after.map_or(ra, |prev| prev.max(ra)));
                        }
                        if !self.should_failover(&err) {
                            return Err(err);
                        }
                        failed_indices.push((idx, is_hard_auth_or_quota_tier_error(&err)));
                        failures.push(format!("{}: {err}", target.provider.provider_id()));
                    }
                }
            }

            if all_transient_retryable
                && !failed_indices.is_empty()
                && retry_attempt < self.rate_limit_max_retries
            {
                let delay =
                    self.rate_limit_backoff_with_hint(retry_attempt, max_retry_after, any_rate_limited);
                tracing::warn!(
                    pool = %self.pool_id,
                    retry = retry_attempt + 1,
                    max_retries = self.rate_limit_max_retries,
                    delay_ms = delay.as_millis() as u64,
                    retry_after_ms = max_retry_after.map(|d| d.as_millis() as u64),
                    reason = if any_rate_limited {
                        "429"
                    } else {
                        "transient_5xx_or_network"
                    },
                    "transient_backoff: retrying stream() after transient upstream failure"
                );
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                last_failures = failures;
                continue;
            }

            for (idx, hard_tier) in failed_indices {
                self.record_failure(idx, hard_tier);
            }
            last_failures = failures;
            break;
        }

        Err(CoreError::Model(format!(
            "[transient:exhausted] all healthy providers in failover pool '{}' failed to start stream: {}",
            self.pool_id,
            last_failures.join("; ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::sha256_hex;

    #[test]
    fn sha256_matches_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }
}
