//! Domain-agnostic typed state, conditional observations, anti-distortion
//! identity reopen invariants, and atomic `radix_state.json` persistence.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex as StdMutex, RwLock};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::observer::{canonicalize_surface, clip_chars, normalize_identity_id, now_epoch_ms};

pub const RADIX_STATE_SCHEMA_VERSION: u32 = 1;
pub const MAX_RAW_SLICES: usize = 12;
pub const MAX_RAW_SLICE_CHARS: usize = 1_000;
const MAX_OBSERVATIONS: usize = 512;
const MAX_FRONTIER_ENTRIES: usize = 512;
const MAX_VERIFIED_ASSETS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityScope { pub id: String, pub label: String, pub kind: String, pub discovered_at_step: usize }

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SurfaceKey(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConditionDim(pub String);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeClass {
    Success, AccessDenied, NotFound, ValidationError, TransientError,
    #[default]
    Unknown,
}

impl OutcomeClass {
    pub fn from_status_code(code: u16) -> Self {
        match code {
            200..=399 => Self::Success,
            401 | 403 => Self::AccessDenied,
            404 | 410 => Self::NotFound,
            400 | 405 | 422 => Self::ValidationError,
            408 | 429 | 500..=599 => Self::TransientError,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success", Self::AccessDenied => "access_denied",
            Self::NotFound => "not_found", Self::ValidationError => "validation_error",
            Self::TransientError => "transient_error", Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedObservation {
    pub surface: String, pub identity: String, pub condition: String,
    pub outcome_code: Option<u16>, pub outcome_class: OutcomeClass,
    pub raw_evidence_ref: String, pub observed_at_step: usize, pub timestamp_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierStatus { #[default] Unexplored, Reopened, Explored, Blocked }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierEntry {
    pub surface: String, pub condition: String, pub priority: u8, pub status: FrontierStatus,
    pub reopened_by_identity: Option<String>, pub last_outcome_class: Option<OutcomeClass>,
    pub last_evidence_ref: Option<String>, pub attempts: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadixStage { #[default] Stage1Fast, Stage2AdvisorActive, YieldSuggested }

impl RadixStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stage1Fast => "stage1_fast",
            Self::Stage2AdvisorActive => "stage2_advisor_active",
            Self::YieldSuggested => "yield_suggested",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdvisorHypothesis {
    pub id: String, pub summary: String, pub target_surface: Option<String>,
    pub suggested_identity: Option<String>, pub confidence: f32, pub delivered: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressTelemetry {
    pub progress_epoch: u64, pub last_progress_ms: u64, pub started_at_ms: u64,
    pub total_steps: usize, pub stagnation_steps: usize, pub stagnation_secs: u64,
    pub stage: RadixStage, pub stage2_entered_ms: Option<u64>, pub advisor_absorbed_ms: Option<u64>,
    pub frontier_covered: usize, pub frontier_total: usize, pub verified_goals: usize,
    pub target_goals: usize, pub advisor_invocations: u32, pub last_advisor_call_ms: Option<u64>,
    pub requeue_count: u32, pub yield_requested: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadixHudSnapshot {
    pub covered: usize, pub total: usize, pub uncovered_high_priority: usize,
    pub reopen_candidates: usize, pub stage: RadixStage, pub next_priority_target: Option<String>,
    pub verified_goals: usize, pub target_goals: usize, pub progress_epoch: u64,
    pub yield_requested: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadixState {
    pub schema_version: u32, pub identities: Vec<IdentityScope>,
    pub observations: Vec<ScopedObservation>, pub frontier: Vec<FrontierEntry>,
    pub verified_assets: Vec<String>, pub telemetry: ProgressTelemetry,
    pub pending_advice: Vec<AdvisorHypothesis>,
}

impl Default for RadixState {
    fn default() -> Self {
        Self::new(now_epoch_ms(), 1, 0)
    }
}

impl RadixState {
    pub fn new(now_ms: u64, target_goals: usize, initial_verified_goals: usize) -> Self {
        Self {
            schema_version: RADIX_STATE_SCHEMA_VERSION,
            identities: vec![IdentityScope {
                id: "anonymous".to_owned(),
                label: "unauthenticated".to_owned(),
                kind: "default".to_owned(),
                discovered_at_step: 0,
            }],
            observations: Vec::new(),
            frontier: Vec::new(),
            verified_assets: Vec::new(),
            telemetry: ProgressTelemetry {
                last_progress_ms: now_ms,
                started_at_ms: now_ms,
                verified_goals: initial_verified_goals,
                target_goals,
                ..ProgressTelemetry::default()
            },
            pending_advice: Vec::new(),
        }
    }

    pub fn mark_progress(&mut self, now_ms: u64) {
        self.telemetry.progress_epoch = self.telemetry.progress_epoch.saturating_add(1);
        self.telemetry.last_progress_ms = now_ms;
        self.telemetry.stagnation_steps = 0;
        self.telemetry.stagnation_secs = 0;
        if self.telemetry.yield_requested {
            self.telemetry.yield_requested = false;
            if self.telemetry.stage == RadixStage::YieldSuggested {
                self.telemetry.stage = RadixStage::Stage2AdvisorActive;
            }
        }
    }

    pub fn recompute_frontier_counts(&mut self) {
        self.telemetry.frontier_total = self.frontier.len();
        self.telemetry.frontier_covered = self
            .frontier
            .iter()
            .filter(|e| matches!(e.status, FrontierStatus::Explored))
            .count();
    }

    /// Registers a new `IdentityScope`, auto-reopening all prior `AccessDenied`
    /// surfaces recorded under other identities into `FrontierStatus::Reopened` (`prio >= 90`).
    pub fn register_identity(&mut self, mut scope: IdentityScope, now_ms: u64) -> bool {
        scope.id = normalize_identity_id(&scope.id);
        if scope.id.is_empty() || self.identities.iter().any(|i| i.id == scope.id) {
            return false;
        }
        let new_id = scope.id.clone();
        self.identities.push(scope);

        let mut seen = BTreeSet::new();
        let denied: Vec<(String, String)> = self.observations.iter()
            .filter(|o| o.outcome_class == OutcomeClass::AccessDenied && o.identity != new_id)
            .filter(|o| seen.insert(o.surface.clone()))
            .map(|o| (o.surface.clone(), o.raw_evidence_ref.clone()))
            .collect();
        let new_cond = format!("auth:{new_id}");
        for (surface, ev_ref) in denied {
            self.reopen_for_identity(&surface, &new_cond, Some(&new_id), Some(ev_ref), 95);
        }
        self.recompute_frontier_counts();
        self.mark_progress(now_ms);
        true
    }

    fn reopen_for_identity(
        &mut self, surface: &str, condition: &str, identity_id: Option<&str>,
        evidence_ref: Option<String>, min_priority: u8,
    ) {
        let norm_surface = canonicalize_surface(surface);
        if norm_surface.is_empty() { return; }
        let prio = min_priority.max(90);
        if let Some(e) = self.frontier.iter_mut().find(|e| e.surface == norm_surface && e.condition == condition) {
            e.status = FrontierStatus::Reopened;
            e.reopened_by_identity = identity_id.map(str::to_owned).or(e.reopened_by_identity.take());
            e.priority = e.priority.max(prio);
            e.last_outcome_class = Some(OutcomeClass::AccessDenied);
            if evidence_ref.is_some() { e.last_evidence_ref = evidence_ref; }
        } else if self.frontier.len() < MAX_FRONTIER_ENTRIES {
            self.frontier.push(FrontierEntry {
                surface: norm_surface, condition: condition.to_owned(), priority: prio,
                status: FrontierStatus::Reopened, reopened_by_identity: identity_id.map(str::to_owned),
                last_outcome_class: Some(OutcomeClass::AccessDenied), last_evidence_ref: evidence_ref, attempts: 0,
            });
        }
    }

    pub fn upsert_frontier(&mut self, raw_surface: &str, raw_cond: &str, prio: u8, now_ms: u64) -> bool {
        let surface = canonicalize_surface(raw_surface);
        let condition = raw_cond.trim().to_owned();
        if surface.is_empty() || condition.is_empty() {
            return false;
        }
        if let Some(e) = self.frontier.iter_mut().find(|e| e.surface == surface && e.condition == condition) {
            if prio > e.priority {
                e.priority = prio;
                self.recompute_frontier_counts();
                return true;
            }
            return false;
        }
        if self.frontier.len() >= MAX_FRONTIER_ENTRIES {
            return false;
        }
        self.frontier.push(FrontierEntry {
            surface, condition, priority: prio, status: FrontierStatus::Unexplored,
            reopened_by_identity: None, last_outcome_class: None, last_evidence_ref: None, attempts: 0,
        });
        self.recompute_frontier_counts();
        self.mark_progress(now_ms);
        true
    }

    pub fn reopen_surface(&mut self, raw_surface: &str, priority: u8, now_ms: u64) -> bool {
        let surface = canonicalize_surface(raw_surface);
        if surface.is_empty() {
            return false;
        }
        let prio = priority.max(90);
        let mut changed = false;
        for e in &mut self.frontier {
            if e.surface == surface && e.status != FrontierStatus::Reopened {
                e.status = FrontierStatus::Reopened;
                e.priority = e.priority.max(prio);
                changed = true;
            }
        }
        if !changed {
            self.reopen_for_identity(&surface, "reopen:semantic", None, None, prio);
            changed = true;
        }
        self.recompute_frontier_counts();
        self.mark_progress(now_ms);
        changed
    }

    pub fn record_observation(&mut self, mut obs: ScopedObservation, now_ms: u64) -> bool {
        obs.surface = canonicalize_surface(&obs.surface);
        obs.identity = normalize_identity_id(&obs.identity);
        if obs.identity.is_empty() { obs.identity = "anonymous".to_owned(); }
        obs.condition = obs.condition.trim().to_owned();
        if obs.condition.is_empty() { obs.condition = "default".to_owned(); }
        if obs.surface.is_empty() { return false; }

        let novel = !self.observations.iter().any(|e| {
            e.surface == obs.surface && e.identity == obs.identity
                && e.condition == obs.condition && e.outcome_class == obs.outcome_class
        });
        if let Some(e) = self.observations.iter_mut().find(|e| {
            e.surface == obs.surface && e.identity == obs.identity && e.condition == obs.condition
        }) {
            e.outcome_code = obs.outcome_code;
            e.outcome_class = obs.outcome_class;
            e.raw_evidence_ref = obs.raw_evidence_ref.clone();
            e.observed_at_step = obs.observed_at_step;
            e.timestamp_ms = obs.timestamp_ms;
        } else {
            if self.observations.len() >= MAX_OBSERVATIONS {
                let pos = self.observations.iter()
                    .position(|o| o.outcome_class != OutcomeClass::AccessDenied)
                    .unwrap_or(0);
                self.observations.remove(pos);
            }
            self.observations.push(obs.clone());
        }

        let auth_cond = format!("auth:{}", obs.identity);
        let mut matched = false;
        for e in &mut self.frontier {
            let cond_matches = e.condition == obs.condition
                || e.condition == auth_cond
                || matches!(
                    e.condition.as_str(),
                    "default" | "semantic" | "reopen:semantic" | "service:endpoint" | "evidence"
                );
            if e.surface == obs.surface && cond_matches {
                matched = true;
                e.attempts = e.attempts.saturating_add(1);
                e.last_outcome_class = Some(obs.outcome_class);
                e.last_evidence_ref = Some(obs.raw_evidence_ref.clone());
                if matches!(e.status, FrontierStatus::Unexplored | FrontierStatus::Reopened) {
                    e.status = FrontierStatus::Explored;
                }
            }
        }
        if !matched && self.frontier.len() < MAX_FRONTIER_ENTRIES {
            self.frontier.push(FrontierEntry {
                surface: obs.surface.clone(), condition: obs.condition.clone(), priority: 75,
                status: FrontierStatus::Explored, reopened_by_identity: None,
                last_outcome_class: Some(obs.outcome_class),
                last_evidence_ref: Some(obs.raw_evidence_ref.clone()), attempts: 1,
            });
        }
        if obs.outcome_class == OutcomeClass::AccessDenied {
            let others: Vec<String> = self.identities.iter()
                .filter(|id| id.id != obs.identity && id.id != "anonymous")
                .map(|id| id.id.clone()).collect();
            for other in others {
                if !self.observations.iter().any(|o| o.surface == obs.surface && o.identity == other) {
                    self.reopen_for_identity(
                        &obs.surface, &format!("auth:{other}"), Some(&other),
                        Some(obs.raw_evidence_ref.clone()), 95,
                    );
                }
            }
        }
        self.recompute_frontier_counts();
        if novel { self.mark_progress(now_ms); }
        novel
    }

    pub fn record_verified_asset(&mut self, raw_asset: &str, now_ms: u64) -> bool {
        let asset = raw_asset.trim();
        if asset.is_empty() || self.verified_assets.iter().any(|a| a == asset)
            || self.verified_assets.len() >= MAX_VERIFIED_ASSETS
        {
            return false;
        }
        self.verified_assets.push(asset.to_owned());
        self.mark_progress(now_ms);
        true
    }

    pub fn update_verified_goals(&mut self, reported: Option<usize>, all_solved: bool, now_ms: u64) -> bool {
        let mut next = self.telemetry.verified_goals;
        if let Some(val) = reported { next = next.max(val); }
        if all_solved && self.telemetry.target_goals > 0 {
            next = next.max(self.telemetry.target_goals);
        }
        if next > self.telemetry.verified_goals {
            self.telemetry.verified_goals = next;
            self.mark_progress(now_ms);
            true
        } else {
            false
        }
    }

    pub fn prioritized_open_frontier(&self, limit: usize) -> Vec<&FrontierEntry> {
        let mut items: Vec<&FrontierEntry> = self.frontier.iter()
            .filter(|e| matches!(e.status, FrontierStatus::Reopened | FrontierStatus::Unexplored))
            .collect();
        items.sort_by(|a, b| {
            u8::from(b.status == FrontierStatus::Reopened)
                .cmp(&u8::from(a.status == FrontierStatus::Reopened))
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.attempts.cmp(&b.attempts))
                .then_with(|| a.surface.cmp(&b.surface))
        });
        items.truncate(limit);
        items
    }

    pub fn hud_snapshot(&self) -> RadixHudSnapshot {
        let open = self.prioritized_open_frontier(1);
        let uncovered_high_priority = self.frontier.iter().filter(|e| {
            e.status == FrontierStatus::Reopened || (e.status == FrontierStatus::Unexplored && e.priority >= 70)
        }).count();
        let reopen_candidates = self.frontier.iter().filter(|e| e.status == FrontierStatus::Reopened).count();
        RadixHudSnapshot {
            covered: self.telemetry.frontier_covered, total: self.telemetry.frontier_total,
            uncovered_high_priority, reopen_candidates, stage: self.telemetry.stage,
            next_priority_target: open.first().map(|e| format!("{} [{}]", e.surface, e.condition)),
            verified_goals: self.telemetry.verified_goals, target_goals: self.telemetry.target_goals,
            progress_epoch: self.telemetry.progress_epoch, yield_requested: self.telemetry.yield_requested,
        }
    }

    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(&json)?;
        tmp.flush()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    pub fn load_if_exists(path: &Path) -> std::io::Result<Option<Self>> {
        if !path.is_file() { return Ok(None); }
        let mut state: Self = serde_json::from_str(&fs::read_to_string(path)?).map_err(std::io::Error::other)?;
        if state.schema_version == 0 { state.schema_version = RADIX_STATE_SCHEMA_VERSION; }
        state.recompute_frontier_counts();
        Ok(Some(state))
    }
}

pub struct RadixSharedState {
    inner: RwLock<RadixState>,
    state_path: StdMutex<Option<PathBuf>>,
    persist_lock: StdMutex<()>,
    recent_raw_slices: StdMutex<VecDeque<String>>,
    pub mapper_in_flight: AtomicBool,
    pub advisor_in_flight: AtomicBool,
    pub advisor_terminal_no_items: AtomicBool,
    pub stage2_notice_pending: AtomicBool,
    pub cancelled: AtomicBool,
    pub unmapped_steps: AtomicUsize,
    pub last_nudged_stagnation_step: AtomicUsize,
    last_action_fingerprint: StdMutex<Option<(String, String)>>,
    last_delivered_hint_hash: StdMutex<Option<String>>,
    latest_platform_hint: StdMutex<Option<String>>,
    pub clock_override_ms: AtomicU64,
}

impl RadixSharedState {
    pub fn new(initial: RadixState, state_path: Option<PathBuf>) -> Self {
        Self {
            inner: RwLock::new(initial), state_path: StdMutex::new(state_path),
            persist_lock: StdMutex::new(()),
            recent_raw_slices: StdMutex::new(VecDeque::with_capacity(MAX_RAW_SLICES)),
            mapper_in_flight: AtomicBool::new(false), advisor_in_flight: AtomicBool::new(false),
            advisor_terminal_no_items: AtomicBool::new(false), stage2_notice_pending: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            unmapped_steps: AtomicUsize::new(0), last_nudged_stagnation_step: AtomicUsize::new(0),
            last_action_fingerprint: StdMutex::new(None),
            last_delivered_hint_hash: StdMutex::new(None),
            latest_platform_hint: StdMutex::new(None),
            clock_override_ms: AtomicU64::new(0),
        }
    }

    pub fn is_cancelled(&self) -> bool { self.cancelled.load(Ordering::Acquire) }

    pub fn clear_platform_hint_state(&self) {
        if let Ok(mut g) = self.last_delivered_hint_hash.lock() { *g = None; }
        if let Ok(mut g) = self.latest_platform_hint.lock() { *g = None; }
    }

    pub fn check_and_record_platform_hint(&self, content: &str, hash: &str) -> bool {
        let mut hguard = self.last_delivered_hint_hash.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
        self.latest_platform_hint.lock().ok().and_then(|g| g.clone())
    }

    pub fn now_ms(&self) -> u64 {
        let ov = self.clock_override_ms.load(Ordering::Acquire);
        if ov > 0 { ov } else { now_epoch_ms() }
    }

    pub fn set_state_path(&self, path: PathBuf) {
        if let Ok(mut g) = self.state_path.lock() { *g = Some(path); }
    }

    pub fn state_path(&self) -> Option<PathBuf> { self.state_path.lock().ok().and_then(|g| g.clone()) }

    pub fn read_state<R>(&self, f: impl FnOnce(&RadixState) -> R) -> R {
        f(&self.inner.read().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    pub fn write_state<R>(&self, f: impl FnOnce(&mut RadixState) -> R) -> R {
        f(&mut self.inner.write().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    pub fn snapshot(&self) -> RadixState { self.read_state(Clone::clone) }
    pub fn hud_snapshot(&self) -> RadixHudSnapshot { self.read_state(RadixState::hud_snapshot) }

    pub fn persist(&self) {
        let _guard = self.persist_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(path) = self.state_path()
            && let Err(err) = self.snapshot().save_atomic(&path)
        {
            tracing::warn!(path = %path.display(), error = %err, "failed to persist radix_state.json");
        }
    }

    pub fn push_raw_slice(&self, raw: String) {
        let clipped = clip_chars(&raw, MAX_RAW_SLICE_CHARS);
        if clipped.is_empty() { return; }
        if let Ok(mut guard) = self.recent_raw_slices.lock() {
            if guard.len() >= MAX_RAW_SLICES { guard.pop_front(); }
            guard.push_back(clipped);
        }
    }

    pub fn recent_slices(&self) -> Vec<String> {
        self.recent_raw_slices.lock().map(|g| g.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn update_action_fingerprint(&self, tool_name: &str, args_hash: &str) -> bool {
        if let Ok(mut guard) = self.last_action_fingerprint.lock() {
            let repeated = guard.as_ref().is_some_and(|(t, h)| t == tool_name && h == args_hash);
            *guard = Some((tool_name.to_owned(), args_hash.to_owned()));
            repeated
        } else {
            false
        }
    }
}
