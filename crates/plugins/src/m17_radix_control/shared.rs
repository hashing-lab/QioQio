//! Thread-safe shared runtime state wrapper (`RadixSharedState`) for `m17_radix_control`.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};

use qioqio_core::PluginContext;
use serde_json::Value;
use tokio::sync::Notify;

use super::observer::{clip_chars, now_epoch_ms};
use super::state::{
    MAX_OBSERVED_RECALL_CUES, MAX_RAW_SLICE_CHARS, MAX_RAW_SLICES, RadixHudSnapshot, RadixState,
};
use super::trace::{RadixTraceEvent, RadixTraceSink, trace_event_from_state};

pub struct RadixSharedState {
    inner: RwLock<RadixState>,
    state_path: StdMutex<Option<PathBuf>>,
    persist_lock: StdMutex<()>,
    recent_raw_slices: StdMutex<VecDeque<String>>,
    pub mapper_in_flight: AtomicBool,
    pub advisor_in_flight: AtomicBool,
    pub advisor_terminal_no_items: AtomicBool,
    pub stage2_notice_pending: AtomicBool,
    pub fatigue_directive_emitted: AtomicBool,
    pub stop_gate_rejected_last: AtomicBool,
    pub cancelled: AtomicBool,
    pub cancel_notify: Arc<Notify>,
    pub unmapped_steps: AtomicUsize,
    pub last_nudged_stagnation_step: AtomicUsize,
    pub same_frontier_nudge_count: AtomicUsize,
    pub consecutive_low_spec_nudges: AtomicUsize,
    last_nudge_frontier_hash: StdMutex<Option<String>>,
    nudged_frontier_history: StdMutex<HashMap<String, usize>>,
    pub last_alerted_goal_rejection_streak: AtomicUsize,
    pub last_alerted_transient_streak: AtomicUsize,
    pub last_alerted_error_streak: AtomicUsize,
    file_read_counts: StdMutex<HashMap<String, usize>>,
    pub last_reread_nudge_excess: AtomicUsize,
    pub steps_since_active_validation: AtomicUsize,
    pub last_validation_pivot_step: AtomicUsize,
    recent_passive_window: StdMutex<VecDeque<bool>>,
    consecutive_error_tracker: StdMutex<(Option<String>, usize)>,
    last_action_fingerprint: StdMutex<Option<(String, String)>>,
    last_delivered_hint_hash: StdMutex<Option<String>>,
    latest_platform_hint: StdMutex<Option<String>>,
    observed_recall_cues: StdMutex<Vec<String>>,
    pending_recall_cues: StdMutex<Vec<String>>,
    recalled_cue_keys: StdMutex<BTreeSet<String>>,
    pub fact_recalls_emitted: AtomicUsize,
    pub last_fact_recall_step: AtomicUsize,
    pub clock_override_ms: AtomicU64,
    trace_sink: StdMutex<Option<RadixTraceSink>>,
    last_plugin_ctx: StdMutex<Option<PluginContext>>,
    bg_tasks: StdMutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl RadixSharedState {
    pub fn new(initial: RadixState, state_path: Option<PathBuf>) -> Self {
        Self {
            inner: RwLock::new(initial),
            state_path: StdMutex::new(state_path),
            persist_lock: StdMutex::new(()),
            recent_raw_slices: StdMutex::new(VecDeque::with_capacity(MAX_RAW_SLICES)),
            mapper_in_flight: AtomicBool::new(false),
            advisor_in_flight: AtomicBool::new(false),
            advisor_terminal_no_items: AtomicBool::new(false),
            stage2_notice_pending: AtomicBool::new(false),
            fatigue_directive_emitted: AtomicBool::new(false),
            stop_gate_rejected_last: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            cancel_notify: Arc::new(Notify::new()),
            unmapped_steps: AtomicUsize::new(0),
            last_nudged_stagnation_step: AtomicUsize::new(0),
            same_frontier_nudge_count: AtomicUsize::new(0),
            consecutive_low_spec_nudges: AtomicUsize::new(0),
            last_nudge_frontier_hash: StdMutex::new(None),
            nudged_frontier_history: StdMutex::new(HashMap::new()),
            last_alerted_goal_rejection_streak: AtomicUsize::new(0),
            last_alerted_transient_streak: AtomicUsize::new(0),
            last_alerted_error_streak: AtomicUsize::new(0),
            file_read_counts: StdMutex::new(HashMap::new()),
            last_reread_nudge_excess: AtomicUsize::new(0),
            steps_since_active_validation: AtomicUsize::new(0),
            last_validation_pivot_step: AtomicUsize::new(0),
            recent_passive_window: StdMutex::new(VecDeque::with_capacity(20)),
            consecutive_error_tracker: StdMutex::new((None, 0)),
            last_action_fingerprint: StdMutex::new(None),
            last_delivered_hint_hash: StdMutex::new(None),
            latest_platform_hint: StdMutex::new(None),
            observed_recall_cues: StdMutex::new(Vec::new()),
            pending_recall_cues: StdMutex::new(Vec::new()),
            recalled_cue_keys: StdMutex::new(BTreeSet::new()),
            fact_recalls_emitted: AtomicUsize::new(0),
            last_fact_recall_step: AtomicUsize::new(usize::MAX),
            clock_override_ms: AtomicU64::new(0),
            trace_sink: StdMutex::new(None),
            last_plugin_ctx: StdMutex::new(None),
            bg_tasks: StdMutex::new(Vec::new()),
        }
    }

    pub fn set_trace_sink(&self, sink: Option<RadixTraceSink>) {
        if let Ok(mut g) = self.trace_sink.lock() {
            *g = sink;
        }
    }

    pub fn trace_sink(&self) -> Option<RadixTraceSink> {
        self.trace_sink.lock().ok().and_then(|g| g.clone())
    }

    pub fn emit_trace(&self, event: &RadixTraceEvent) {
        if let Some(sink) = self.trace_sink() {
            sink.emit(event);
        }
    }

    pub fn emit_state_trace(&self, event_name: &str, vantage: &str, details: Value) {
        let Some(sink) = self.trace_sink() else {
            return;
        };
        let ev = self.read_state(|s| trace_event_from_state(event_name, s, vantage, details));
        sink.emit(&ev);
    }

    pub fn set_plugin_context(&self, ctx: Option<PluginContext>) {
        if let Ok(mut g) = self.last_plugin_ctx.lock() {
            *g = ctx;
        }
    }

    pub fn plugin_context(&self) -> Option<PluginContext> {
        self.last_plugin_ctx.lock().ok().and_then(|g| g.clone())
    }

    pub fn track_bg_task(&self, handle: tokio::task::JoinHandle<()>) {
        if let Ok(mut g) = self.bg_tasks.lock() {
            g.retain(|h| !h.is_finished());
            g.push(handle);
        }
    }

    pub fn abort_bg_tasks(&self) {
        if let Ok(mut g) = self.bg_tasks.lock() {
            for h in g.drain(..) {
                h.abort();
            }
        }
    }

    pub fn set_cancelled(&self, val: bool) {
        self.cancelled.store(val, Ordering::Release);
        if val {
            self.cancel_notify.notify_waiters();
            self.abort_bg_tasks();
        }
    }

    pub fn reset_recall_state(&self) {
        self.fact_recalls_emitted.store(0, Ordering::Release);
        self.last_fact_recall_step.store(usize::MAX, Ordering::Release);
        if let Ok(mut g) = self.observed_recall_cues.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.pending_recall_cues.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.recalled_cue_keys.lock() {
            g.clear();
        }
    }

    /// Resets per-compaction-epoch passive recall quota and deduplication keys without
    /// backfilling historical `observed_recall_cues` into `pending_recall_cues`.
    /// Post-compaction turns stay silent until fresh tool output actually observes a cue again.
    pub fn reset_recall_epoch(&self) {
        self.fact_recalls_emitted.store(0, Ordering::Release);
        self.last_fact_recall_step.store(usize::MAX, Ordering::Release);
        if let Ok(mut g) = self.pending_recall_cues.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.recalled_cue_keys.lock() {
            g.clear();
        }
    }

    /// Resets the passive fact-recall quota (e.g. upon `NewVantage` / `EnvEpochBump`) so
    /// subsequent hosts or environment epochs are not starved by prior hops.
    pub fn reset_fact_recall_quota(&self) {
        self.fact_recalls_emitted.store(0, Ordering::Release);
        self.last_fact_recall_step.store(usize::MAX, Ordering::Release);
    }

    /// Checks whether a passive fact recall is permitted at `current_step` under the configured
    /// per-epoch quota (`0` disables passive recall) and minimum step cooldown.
    pub fn can_emit_fact_recall(
        &self,
        current_step: usize,
        max_per_epoch: usize,
        cooldown_steps: usize,
    ) -> bool {
        if max_per_epoch == 0 {
            return false;
        }
        if self.fact_recalls_emitted.load(Ordering::Acquire) >= max_per_epoch {
            return false;
        }
        let last_step = self.last_fact_recall_step.load(Ordering::Acquire);
        if last_step == usize::MAX || cooldown_steps == 0 {
            return true;
        }
        current_step.saturating_sub(last_step) >= cooldown_steps
    }

    /// Records an emitted passive fact recall at `current_step`.
    pub fn record_fact_recall_emitted(&self, current_step: usize) {
        self.fact_recalls_emitted.fetch_add(1, Ordering::AcqRel);
        self.last_fact_recall_step.store(current_step, Ordering::Release);
    }

    pub fn record_recall_cues(&self, cues: &[String]) {
        if cues.is_empty() {
            return;
        }
        let mut observed = self
            .observed_recall_cues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut pending = self
            .pending_recall_cues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let recalled = self
            .recalled_cue_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        for raw in cues {
            let trimmed = raw.trim();
            if trimmed.len() < 3 {
                continue;
            }
            let norm = trimmed.to_ascii_lowercase();
            if !observed.iter().any(|c| c.eq_ignore_ascii_case(&norm)) {
                if observed.len() >= MAX_OBSERVED_RECALL_CUES {
                    observed.remove(0);
                }
                observed.push(norm.clone());
            }
            if !recalled.contains(&norm)
                && !pending.iter().any(|c| c.eq_ignore_ascii_case(&norm))
                && pending.len() < 8
            {
                pending.push(norm);
            }
        }
    }

    pub fn take_pending_recall_cues(&self) -> Vec<String> {
        let mut pending = self
            .pending_recall_cues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending.is_empty() {
            return Vec::new();
        }
        let mut recalled = self
            .recalled_cue_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let drained = std::mem::take(&mut *pending);
        let mut fresh = Vec::new();
        for cue in drained {
            if recalled.insert(cue.clone()) {
                fresh.push(cue);
            }
        }
        fresh
    }

    pub fn reset_alert_streaks(&self) {
        self.last_alerted_goal_rejection_streak
            .store(0, Ordering::Release);
        self.last_alerted_transient_streak
            .store(0, Ordering::Release);
        self.last_alerted_error_streak.store(0, Ordering::Release);
        self.last_reread_nudge_excess.store(0, Ordering::Release);
        self.steps_since_active_validation
            .store(0, Ordering::Release);
        self.last_validation_pivot_step.store(0, Ordering::Release);
        self.reset_nudge_backoff();
        if let Ok(mut g) = self.nudged_frontier_history.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.consecutive_error_tracker.lock() {
            *g = (None, 0);
        }
        if let Ok(mut g) = self.file_read_counts.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.recent_passive_window.lock() {
            g.clear();
        }
    }

    pub fn record_file_read(&self, raw_path: &str) {
        let norm = raw_path.trim().replace('\\', "/");
        if norm.is_empty() {
            return;
        }
        if let Ok(mut g) = self.file_read_counts.lock() {
            let entry = g.entry(norm).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    pub fn clear_file_read(&self, raw_path: &str) {
        let norm = raw_path.trim().replace('\\', "/");
        if norm.is_empty() {
            return;
        }
        if let Ok(mut g) = self.file_read_counts.lock() {
            g.remove(&norm);
        }
    }

    /// Returns `(max_single_file_reads, total_excess_rereads, top_reread_files)` for files read
    /// more than once without being modified in between.
    pub fn reread_churn_summary(&self) -> (usize, usize, Vec<(String, usize)>) {
        let Ok(g) = self.file_read_counts.lock() else {
            return (0, 0, Vec::new());
        };
        let mut max_single = 0usize;
        let mut total_excess = 0usize;
        let mut repeated: Vec<(String, usize)> = Vec::new();
        for (path, &cnt) in g.iter() {
            if cnt > max_single {
                max_single = cnt;
            }
            if cnt > 1 {
                total_excess = total_excess.saturating_add(cnt - 1);
                let short = path
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(path.as_str())
                    .to_owned();
                repeated.push((short, cnt));
            }
        }
        repeated.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        repeated.truncate(4);
        (max_single, total_excess, repeated)
    }

    pub fn record_step_activity(&self, is_passive_read: bool, is_active_validation: bool) {
        const WINDOW: usize = 20;
        if let Ok(mut g) = self.recent_passive_window.lock() {
            if g.len() >= WINDOW {
                g.pop_front();
            }
            g.push_back(is_passive_read);
        }
        if is_active_validation {
            self.mark_active_validation();
        } else {
            self.steps_since_active_validation
                .fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn mark_active_validation(&self) {
        self.steps_since_active_validation
            .store(0, Ordering::Release);
        self.last_validation_pivot_step.store(0, Ordering::Release);
    }

    /// Returns `(window_len, passive_read_pct)` over the recent sliding step window (`<= 20`).
    pub fn passive_read_window_ratio_pct(&self) -> (usize, usize) {
        let Ok(g) = self.recent_passive_window.lock() else {
            return (0, 0);
        };
        let total = g.len();
        if total == 0 {
            return (0, 0);
        }
        let passive = g.iter().filter(|&&b| b).count();
        (total, (passive * 100) / total)
    }

    pub fn reset_nudge_backoff(&self) {
        self.last_nudged_stagnation_step
            .store(0, Ordering::Release);
        self.same_frontier_nudge_count.store(0, Ordering::Release);
        self.consecutive_low_spec_nudges.store(0, Ordering::Release);
        if let Ok(mut g) = self.last_nudge_frontier_hash.lock() {
            *g = None;
        }
    }

    pub fn nudge_same_frontier_count(&self, frontier_hash: &str) -> usize {
        let guard = self
            .last_nudge_frontier_hash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_deref() == Some(frontier_hash) {
            self.same_frontier_nudge_count.load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn nudge_frontier_history_count(&self, frontier_hash: &str) -> usize {
        self.nudged_frontier_history
            .lock()
            .ok()
            .and_then(|g| g.get(frontier_hash).copied())
            .unwrap_or(0)
    }

    pub fn consecutive_low_spec_nudge_count(&self) -> usize {
        self.consecutive_low_spec_nudges.load(Ordering::Acquire)
    }

    pub fn record_nudge_emitted(
        &self,
        stagnation_step: usize,
        frontier_hash: String,
        track_non_empty_history: bool,
        is_low_spec_only: bool,
    ) {
        self.last_nudged_stagnation_step
            .store(stagnation_step, Ordering::Release);
        if is_low_spec_only {
            self.consecutive_low_spec_nudges
                .fetch_add(1, Ordering::AcqRel);
        } else {
            self.consecutive_low_spec_nudges.store(0, Ordering::Release);
        }
        if track_non_empty_history
            && let Ok(mut hist) = self.nudged_frontier_history.lock()
        {
            if hist.len() >= 64 && !hist.contains_key(&frontier_hash) {
                hist.clear();
            }
            let entry = hist.entry(frontier_hash.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        let mut guard = self
            .last_nudge_frontier_hash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_deref() == Some(frontier_hash.as_str()) {
            self.same_frontier_nudge_count
                .fetch_add(1, Ordering::AcqRel);
        } else {
            *guard = Some(frontier_hash);
            self.same_frontier_nudge_count.store(1, Ordering::Release);
        }
    }

    pub fn record_tool_error_fingerprint(
        &self,
        tool_name: &str,
        is_error: bool,
        output_snippet: &str,
    ) -> usize {
        let mut guard = self
            .consecutive_error_tracker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !is_error {
            *guard = (None, 0);
            self.last_alerted_error_streak.store(0, Ordering::Release);
            return 0;
        }
        let first_line = output_snippet
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let fp = format!(
            "{tool_name}:{}",
            qioqio_core::fnv1a_hex(clip_chars(first_line, 160).as_bytes())
        );
        if guard.0.as_deref() == Some(fp.as_str()) {
            guard.1 = guard.1.saturating_add(1);
        } else {
            guard.0 = Some(fp);
            guard.1 = 1;
            self.last_alerted_error_streak.store(0, Ordering::Release);
        }
        guard.1
    }

    pub fn consecutive_same_error_streak(&self) -> usize {
        self.consecutive_error_tracker
            .lock()
            .map(|g| g.1)
            .unwrap_or(0)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn clear_platform_hint_state(&self) {
        if let Ok(mut g) = self.last_delivered_hint_hash.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.latest_platform_hint.lock() {
            *g = None;
        }
    }

    pub fn check_and_record_platform_hint(&self, content: &str, hash: &str) -> bool {
        let mut hguard = self
            .last_delivered_hint_hash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if hguard.as_deref() == Some(hash) {
            return false;
        }
        *hguard = Some(hash.to_owned());
        drop(hguard);
        if let Ok(mut cguard) = self.latest_platform_hint.lock() {
            *cguard = Some(clip_chars(content, 2_000));
        }
        true
    }

    pub fn latest_platform_hint(&self) -> Option<String> {
        self.latest_platform_hint
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn now_ms(&self) -> u64 {
        let ov = self.clock_override_ms.load(Ordering::Acquire);
        if ov > 0 { ov } else { now_epoch_ms() }
    }

    pub fn set_state_path(&self, path: PathBuf) {
        if let Ok(mut g) = self.state_path.lock() {
            *g = Some(path);
        }
    }

    pub fn state_path(&self) -> Option<PathBuf> {
        self.state_path.lock().ok().and_then(|g| g.clone())
    }

    pub fn read_state<R>(&self, f: impl FnOnce(&RadixState) -> R) -> R {
        f(&self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    pub fn write_state<R>(&self, f: impl FnOnce(&mut RadixState) -> R) -> R {
        f(&mut self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    pub fn snapshot(&self) -> RadixState {
        self.read_state(Clone::clone)
    }

    pub fn hud_snapshot(&self) -> RadixHudSnapshot {
        self.read_state(RadixState::hud_snapshot)
    }

    pub fn persist(&self) {
        let _guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(path) = self.state_path()
            && let Err(err) = self.snapshot().save_atomic(&path)
        {
            tracing::warn!(path = %path.display(), error = %err, "failed to persist radix_state.json");
        }
    }

    pub fn push_raw_slice(&self, raw: String) {
        let clipped = clip_chars(&raw, MAX_RAW_SLICE_CHARS);
        if clipped.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.recent_raw_slices.lock() {
            if guard.len() >= MAX_RAW_SLICES {
                guard.pop_front();
            }
            guard.push_back(clipped);
        }
    }

    pub fn recent_slices(&self) -> Vec<String> {
        self.recent_raw_slices
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn update_action_fingerprint(&self, tool_name: &str, args_hash: &str) -> bool {
        if let Ok(mut guard) = self.last_action_fingerprint.lock() {
            let repeated = guard
                .as_ref()
                .is_some_and(|(t, h)| t == tool_name && h == args_hash);
            *guard = Some((tool_name.to_owned(), args_hash.to_owned()));
            repeated
        } else {
            false
        }
    }
}

impl Drop for RadixSharedState {
    fn drop(&mut self) {
        self.abort_bg_tasks();
    }
}
