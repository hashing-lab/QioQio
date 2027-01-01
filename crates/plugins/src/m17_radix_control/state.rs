//! Domain-agnostic typed state, conditional observations, 4-D `(surface, vantage)` frontier,
//! typed reopen invariants, pause-duration compensation, and atomic `radix_state.json` persistence.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::endpoint_map::{
    http_surface_path, http_surface_to_tcp_key, map_surface_to_remote,
    migrate_frontier_for_tunnel, migrate_observations_for_tunnel, normalize_local_tunnel_key,
    normalize_remote_tunnel_target, resolve_surface_through_tunnels, surface_to_host_port,
};
use super::gating::{
    MAX_EPHEMERAL_IDENTITIES, MAX_EPHEMERAL_PER_FAMILY, MAX_UNEXPLORED_PER_BUCKET,
    can_reopen_entry, ephemeral_family_key, is_synthetic_step_asset, structural_surface_bucket,
};
use super::observer::{
    canonicalize_surface_with_aliases, contains_ident_token, normalize_identity_id, now_epoch_ms,
};

pub use super::shared::RadixSharedState;

pub const RADIX_STATE_SCHEMA_VERSION: u32 = 2;
pub const MAX_RAW_SLICES: usize = 12;
pub const MAX_RAW_SLICE_CHARS: usize = 1_000;
const MAX_OBSERVATIONS: usize = 512;
const MAX_FRONTIER_ENTRIES: usize = 512;
const MAX_VERIFIED_ASSETS: usize = 256;
const MAX_LOCAL_TUNNELS: usize = 128;
pub(crate) const MAX_OBSERVED_RECALL_CUES: usize = 24;
const MAX_ACCESS_DENIED_PROGRESS_PER_IDENTITY: usize = 5;

pub fn normalize_vantage(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

pub fn is_valid_identity_id(id: &str) -> bool {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.ends_with(['\\', '/', ':', '@'])
    {
        return false;
    }
    if let Some((prefix, val)) = trimmed.split_once(':') {
        if prefix.is_empty() || val.is_empty() || val.starts_with(['\\', '/', '@']) {
            return false;
        }
        if let Some((dom, user)) = val.split_once('\\')
            && (dom.is_empty() || user.is_empty())
        {
            return false;
        }
        if let Some((user, realm)) = val.split_once('@')
            && (user.is_empty() || realm.is_empty())
        {
            return false;
        }
    }
    true
}

pub fn is_ephemeral_identity(id: &str, kind: &str) -> bool {
    let id_l = id.trim().to_ascii_lowercase();
    let kind_l = kind.trim().to_ascii_lowercase();
    matches!(
        kind_l.as_str(),
        "cookie" | "session" | "session_cookie" | "csrf" | "nonce" | "ephemeral"
    ) || kind_l.starts_with("cookie:")
        || kind_l.starts_with("session:")
        || kind_l.contains("cookie")
        || kind_l.contains("session")
        || id_l.starts_with("cookie:")
        || id_l.starts_with("jwt:")
        || id_l.starts_with("session:")
        || id_l.starts_with("csrf:")
        || id_l.starts_with("cred:session")
        || id_l.starts_with("cred:access_token")
        || id_l.starts_with("cred:token:")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectiveMode {
    #[default]
    Reachability,
    Coverage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityScope {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub discovered_at_step: usize,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default)]
    pub stale: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SurfaceKey(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConditionDim(pub String);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeClass {
    Success,
    AccessDenied,
    BlockedByFilter,
    NotFound,
    ValidationError,
    TransientError,
    #[default]
    Unknown,
}

impl OutcomeClass {
    pub fn from_status_code(code: u16) -> Self {
        match code {
            200..=399 => Self::Success,
            401 | 403 => Self::AccessDenied,
            406 => Self::BlockedByFilter,
            404 | 410 => Self::NotFound,
            400 | 405 | 422 => Self::ValidationError,
            408 | 429 | 500..=599 => Self::TransientError,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::AccessDenied => "access_denied",
            Self::BlockedByFilter => "blocked_by_filter",
            Self::NotFound => "not_found",
            Self::ValidationError => "validation_error",
            Self::TransientError => "transient_error",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedObservation {
    pub surface: String,
    pub identity: String,
    pub condition: String,
    pub outcome_code: Option<u16>,
    pub outcome_class: OutcomeClass,
    pub raw_evidence_ref: String,
    pub observed_at_step: usize,
    pub timestamp_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierStatus {
    #[default]
    Unexplored,
    Reopened,
    Explored,
    Blocked,
    Deferred,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReopenTrigger {
    NewIdentity { identity_id: String },
    NewVantage { vantage: String },
    NewSecretOrKey { key_id: String },
    NewArtifact { artifact_ref: String },
    EnvEpochBump { epoch_tag: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierEntry {
    pub surface: String,
    pub condition: String,
    #[serde(default)]
    pub vantage: String,
    pub priority: u8,
    pub status: FrontierStatus,
    pub reopened_by_identity: Option<String>,
    pub last_outcome_class: Option<OutcomeClass>,
    pub last_evidence_ref: Option<String>,
    pub attempts: u32,
    #[serde(default)]
    pub reopen_count: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadixStage {
    #[default]
    Stage1Fast,
    Stage2AdvisorActive,
    YieldSuggested,
}

impl RadixStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stage1Fast => "stage1_fast",
            Self::Stage2AdvisorActive => "stage2_advisor_active",
            Self::YieldSuggested => "yield_suggested",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkPhase {
    Exploring,
    InspectingCode,
    AuthoringTest,
    DebuggingExecution,
    Verified,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum YieldReason {
    Stagnation { secs: u64 },
    CompactionFatigue { count: usize },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdvisorHypothesis {
    pub id: String,
    pub summary: String,
    pub target_surface: Option<String>,
    pub suggested_identity: Option<String>,
    pub confidence: f32,
    pub delivered: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressTelemetry {
    pub progress_epoch: u64,
    pub last_progress_ms: u64,
    #[serde(default)]
    pub milestone_epoch: u64,
    #[serde(default)]
    pub last_milestone_ms: u64,
    #[serde(default)]
    pub milestone_stagnation_secs: u64,
    pub started_at_ms: u64,
    pub total_steps: usize,
    pub stagnation_steps: usize,
    pub stagnation_secs: u64,
    pub stage: RadixStage,
    pub stage2_entered_ms: Option<u64>,
    pub advisor_absorbed_ms: Option<u64>,
    pub frontier_covered: usize,
    pub frontier_total: usize,
    pub verified_goals: usize,
    pub target_goals: usize,
    pub advisor_invocations: u32,
    pub last_advisor_call_ms: Option<u64>,
    pub requeue_count: u32,
    pub yield_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yield_reason: Option<YieldReason>,
    #[serde(default)]
    pub suspend_requested: bool,
    #[serde(default)]
    pub total_paused_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at_ms: Option<u64>,
    #[serde(default)]
    pub consecutive_goal_rejections: u32,
    #[serde(default)]
    pub consecutive_transient_errors: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_env_epoch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_phase: Option<WorkPhase>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadixHudSnapshot {
    pub covered: usize,
    pub total: usize,
    pub uncovered_high_priority: usize,
    pub reopen_candidates: usize,
    pub stage: RadixStage,
    pub next_priority_target: Option<String>,
    pub verified_goals: usize,
    pub target_goals: usize,
    pub progress_epoch: u64,
    pub yield_requested: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadixState {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_head_event_id: Option<String>,
    pub identities: Vec<IdentityScope>,
    pub observations: Vec<ScopedObservation>,
    pub frontier: Vec<FrontierEntry>,
    pub verified_assets: Vec<String>,
    pub telemetry: ProgressTelemetry,
    pub pending_advice: Vec<AdvisorHypothesis>,
    /// Cross-step memory of local tunnel/proxy listener endpoints (`127.0.0.1:<lport>`):
    /// `None` denotes a dynamic SOCKS/proxy listener (`-D`, `--socks5`, `*_proxy`),
    /// `Some("<rhost>:<rport>")` denotes a local port-forward (`-L`) mapped to a remote target.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub local_tunnels: BTreeMap<String, Option<String>>,
    #[serde(skip)]
    pub primary_hosts: Vec<String>,
}

impl Default for RadixState {
    fn default() -> Self {
        Self::new(now_epoch_ms(), 1, 0)
    }
}

/// Shifts active `ProgressTelemetry` clocks forward by `delta_ms` upon resuming from a pause
/// so stagnation, Stage-2, and yield timers never falsely expire due to paused wall time.
pub fn compensate_paused_duration(state: &mut RadixState, delta_ms: u64) {
    if delta_ms == 0 {
        return;
    }
    let t = &mut state.telemetry;
    t.last_progress_ms = t.last_progress_ms.saturating_add(delta_ms);
    if t.last_milestone_ms > 0 {
        t.last_milestone_ms = t.last_milestone_ms.saturating_add(delta_ms);
    }
    t.started_at_ms = t.started_at_ms.saturating_add(delta_ms);
    if let Some(ref mut ms) = t.stage2_entered_ms {
        *ms = ms.saturating_add(delta_ms);
    }
    if let Some(ref mut ms) = t.advisor_absorbed_ms {
        *ms = ms.saturating_add(delta_ms);
    }
    if let Some(ref mut ms) = t.last_advisor_call_ms {
        *ms = ms.saturating_add(delta_ms);
    }
    t.total_paused_ms = t.total_paused_ms.saturating_add(delta_ms);
}

const MAX_CODE_SURFACE_VERIFY_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) fn is_code_surface_ref(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("code://") {
        return true;
    }
    if trimmed.contains("://") || trimmed.starts_with('/') {
        return false;
    }
    if trimmed.contains("::") || trimmed.contains('#') {
        return true;
    }
    if trimmed.contains('/') {
        let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
        if let Some((_, ext)) = base.rsplit_once('.') {
            return !ext.is_empty()
                && ext.len() <= 12
                && ext.chars().all(|c| c.is_ascii_alphanumeric());
        }
    }
    false
}

pub(crate) fn normalize_code_match_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed.strip_prefix("code://").unwrap_or(trimmed);
    let norm = without_scheme.replace('\\', "/");
    let clean = norm.trim_start_matches("./");
    if let Some((path, sym)) = clean.split_once('#') {
        format!("{path}::{sym}")
    } else {
        clean.to_owned()
    }
}

pub(crate) fn surfaces_equivalent(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if is_code_surface_ref(a) && is_code_surface_ref(b) {
        let ka = normalize_code_match_key(a);
        let kb = normalize_code_match_key(b);
        !ka.is_empty() && ka == kb
    } else {
        false
    }
}

fn strip_optional_line_suffix(path: &str) -> &str {
    if let Some((prefix, rest)) = path.rsplit_once(':')
        && !prefix.is_empty()
        && !rest.is_empty()
        && rest
            .split('-')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        prefix
    } else {
        path
    }
}

fn split_code_surface_path_and_symbol(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed.strip_prefix("code://").unwrap_or(trimmed);
    if without_scheme.contains("://") {
        return None;
    }
    let norm = without_scheme.replace('\\', "/");
    let clean = norm.trim_start_matches("./");
    let (raw_path, raw_sym) = if let Some((p, s)) = clean.split_once('#') {
        (p, Some(s))
    } else if let Some((p, s)) = clean.split_once("::") {
        (p, Some(s))
    } else {
        (clean, None)
    };
    let path_str = strip_optional_line_suffix(raw_path.trim()).trim();
    if path_str.is_empty() {
        return None;
    }
    let sym = raw_sym.and_then(|s| {
        let before_paren = s.trim().split('(').next().unwrap_or("");
        let tail = before_paren
            .rsplit_once([':', '.'])
            .map_or(before_paren, |(_, t)| t);
        let cleaned = tail.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        (!cleaned.is_empty()).then(|| cleaned.to_owned())
    });
    Some((path_str.to_owned(), sym))
}

/// Validates that a code surface reference (`code://path#sym`, `path::sym`, or `path/file.ext`)
/// resolves to an existing regular file contained within `work_dir`, and when a symbol suffix is
/// present, that the identifier actually appears in that file.
pub(crate) fn validate_code_surface_in_workdir(raw: &str, work_dir: &Path) -> bool {
    let Some((rel_path_str, opt_sym)) = split_code_surface_path_and_symbol(raw) else {
        return false;
    };
    let rel_path = Path::new(&rel_path_str);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let Ok(canon_root) = fs::canonicalize(work_dir) else {
        return false;
    };
    let Ok(canon_file) = fs::canonicalize(work_dir.join(rel_path)) else {
        return false;
    };
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return false;
    }
    if let Some(sym) = opt_sym
        && sym.len() >= 2
    {
        let Ok(meta) = fs::metadata(&canon_file) else {
            return false;
        };
        if meta.len() <= MAX_CODE_SURFACE_VERIFY_BYTES {
            let Ok(bytes) = fs::read(&canon_file) else {
                return false;
            };
            let text = String::from_utf8_lossy(&bytes);
            if !contains_ident_token(&text, &sym) {
                return false;
            }
        }
    }
    true
}

pub(crate) fn entry_matches_key(
    entry: &FrontierEntry,
    surface: &str,
    condition: &str,
    vantage: &str,
) -> bool {
    if !surfaces_equivalent(&entry.surface, surface) || entry.vantage != vantage {
        return false;
    }
    if vantage.is_empty() {
        entry.condition == condition
    } else {
        entry.condition == condition
            || entry.condition == "default"
            || condition == "default"
    }
}

impl RadixState {
    pub fn new(now_ms: u64, target_goals: usize, initial_verified_goals: usize) -> Self {
        Self {
            schema_version: RADIX_STATE_SCHEMA_VERSION,
            last_head_event_id: None,
            identities: vec![IdentityScope {
                id: "anonymous".to_owned(),
                label: "unauthenticated".to_owned(),
                kind: "default".to_owned(),
                discovered_at_step: 0,
                ephemeral: false,
                stale: false,
            }],
            observations: Vec::new(),
            frontier: Vec::new(),
            verified_assets: Vec::new(),
            telemetry: ProgressTelemetry {
                last_progress_ms: now_ms,
                last_milestone_ms: now_ms,
                started_at_ms: now_ms,
                verified_goals: initial_verified_goals,
                target_goals,
                ..ProgressTelemetry::default()
            },
            pending_advice: Vec::new(),
            local_tunnels: BTreeMap::new(),
            primary_hosts: Vec::new(),
        }
    }

    pub fn register_local_tunnel(&mut self, local_hp: &str, remote_hp: Option<&str>) -> bool {
        let Some(key) = normalize_local_tunnel_key(local_hp) else {
            return false;
        };
        let remote = remote_hp.and_then(normalize_remote_tunnel_target);
        let mut changed = false;
        if let Some(existing) = self.local_tunnels.get_mut(&key) {
            if let Some(new_remote) = remote
                && existing.as_deref() != Some(new_remote.as_str())
            {
                *existing = Some(new_remote);
                changed = true;
            }
        } else if self.local_tunnels.len() < MAX_LOCAL_TUNNELS {
            self.local_tunnels.insert(key.clone(), remote);
            changed = true;
        }
        let resolved_remote = self.local_tunnels.get(&key).and_then(Clone::clone);
        changed |= migrate_observations_for_tunnel(
            &mut self.observations,
            &key,
            resolved_remote.as_deref(),
            &self.primary_hosts,
        );
        if migrate_frontier_for_tunnel(
            &mut self.frontier,
            &key,
            resolved_remote.as_deref(),
            &self.primary_hosts,
        ) {
            self.recompute_frontier_counts();
            changed = true;
        }
        changed
    }

    pub fn is_local_tunnel_host_port(&self, hp: &str) -> bool {
        normalize_local_tunnel_key(hp)
            .is_some_and(|key| self.local_tunnels.contains_key(&key))
    }

    pub fn resolve_local_tunnel_remote(&self, hp: &str) -> Option<&str> {
        let key = normalize_local_tunnel_key(hp)?;
        self.local_tunnels
            .get(&key)
            .and_then(|opt| opt.as_deref())
    }

    pub(crate) fn resolve_surface_through_tunnels(&self, raw_surface: &str) -> Option<String> {
        resolve_surface_through_tunnels(raw_surface, &self.local_tunnels, &self.primary_hosts)
    }

    pub fn set_primary_hosts(&mut self, hosts: Vec<String>) {
        let mut deduped = Vec::new();
        for raw in hosts {
            let clean = raw
                .trim()
                .trim_matches(['[', ']'])
                .to_ascii_lowercase();
            if !clean.is_empty() && !deduped.iter().any(|h| h == &clean) {
                deduped.push(clean);
            }
        }
        self.primary_hosts = deduped;
    }

    pub fn normalize_surface(&self, raw: &str) -> String {
        canonicalize_surface_with_aliases(raw, &self.primary_hosts)
    }

    /// Marks ephemeral runtime session identities (`cookie:*`, `jwt:*`, runtime tokens) as stale
    /// after an environment restart/requeue while keeping durable credentials and routes intact.
    pub fn mark_ephemeral_identities_stale(&mut self) -> usize {
        let mut stale_ids = BTreeSet::new();
        for ident in &mut self.identities {
            if ident.id == "anonymous" {
                continue;
            }
            if ident.ephemeral || is_ephemeral_identity(&ident.id, &ident.kind) {
                ident.ephemeral = true;
                ident.stale = true;
                stale_ids.insert(ident.id.clone());
            }
        }
        if !stale_ids.is_empty() {
            for entry in &mut self.frontier {
                if entry.status == FrontierStatus::Reopened
                    && entry
                        .reopened_by_identity
                        .as_deref()
                        .is_some_and(|id| stale_ids.contains(id))
                {
                    entry.reopened_by_identity = None;
                    if entry.condition.starts_with("auth:") {
                        entry.condition = "reopen:reauth".to_owned();
                    }
                }
            }
        }
        self.recompute_frontier_counts();
        stale_ids.len()
    }

    pub fn ensure_milestone_clock(&mut self, fallback_ms: u64) {
        if self.telemetry.last_milestone_ms == 0 {
            self.telemetry.last_milestone_ms = if self.telemetry.started_at_ms > 0 {
                self.telemetry.started_at_ms
            } else {
                fallback_ms
            };
        }
    }

    pub fn mark_milestone(&mut self, now_ms: u64) {
        self.telemetry.milestone_epoch = self.telemetry.milestone_epoch.saturating_add(1);
        self.telemetry.last_milestone_ms = now_ms;
        self.telemetry.milestone_stagnation_secs = 0;
        self.mark_progress(now_ms);
    }

    pub fn mark_progress(&mut self, now_ms: u64) {
        self.telemetry.progress_epoch = self.telemetry.progress_epoch.saturating_add(1);
        self.telemetry.last_progress_ms = now_ms;
        self.telemetry.stagnation_steps = 0;
        self.telemetry.stagnation_secs = 0;
        if self.telemetry.yield_requested {
            self.telemetry.yield_requested = false;
            self.telemetry.yield_reason = None;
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

    /// Registers a new `IdentityScope`. Durable (`!ephemeral`) identities advance the strategic
    /// milestone clock and reopen prior `AccessDenied` surfaces (bounded by reopen caps).
    /// Ephemeral session handles (`cookie:*`, `jwt:*`, etc.) are tracked with bounded retention
    /// but NEVER trigger global reopen fan-out or reset stagnation clocks.
    pub fn register_identity(&mut self, mut scope: IdentityScope, now_ms: u64) -> bool {
        scope.id = normalize_identity_id(&scope.id);
        if !is_valid_identity_id(&scope.id) {
            return false;
        }
        scope.stale = false;
        scope.ephemeral = scope.ephemeral || is_ephemeral_identity(&scope.id, &scope.kind);
        let is_ephemeral = scope.ephemeral;
        let new_id = scope.id.clone();
        let eph_family = if is_ephemeral {
            Some(ephemeral_family_key(&new_id, &scope.kind))
        } else {
            None
        };
        let had_active_same_family = eph_family.as_deref().is_some_and(|fam| {
            self.identities.iter().any(|i| {
                i.ephemeral && !i.stale && ephemeral_family_key(&i.id, &i.kind) == fam
            })
        });
        if let Some(existing) = self.identities.iter_mut().find(|i| i.id == new_id) {
            if !existing.stale {
                return false;
            }
            existing.stale = false;
            existing.label = scope.label;
            existing.kind = scope.kind;
            existing.discovered_at_step = scope.discovered_at_step;
            existing.ephemeral = scope.ephemeral;
        } else {
            if let Some(ref fam) = eph_family {
                let same_fam_count = self
                    .identities
                    .iter()
                    .filter(|i| i.ephemeral && ephemeral_family_key(&i.id, &i.kind) == *fam)
                    .count();
                if same_fam_count >= MAX_EPHEMERAL_PER_FAMILY
                    && let Some(oldest_fam_idx) = self
                        .identities
                        .iter()
                        .position(|i| i.ephemeral && ephemeral_family_key(&i.id, &i.kind) == *fam)
                {
                    self.identities.remove(oldest_fam_idx);
                }
                let eph_count = self.identities.iter().filter(|i| i.ephemeral).count();
                if eph_count >= MAX_EPHEMERAL_IDENTITIES
                    && let Some(oldest_idx) = self.identities.iter().position(|i| i.ephemeral)
                {
                    self.identities.remove(oldest_idx);
                }
            }
            self.identities.push(scope);
        }

        // Rotating handles within an already-seen ephemeral family (e.g. fresh PHPSESSID per curl)
        // must NOT trigger global reopen fan-out or reset stagnation clocks.
        if is_ephemeral && had_active_same_family {
            return true;
        }

        let mut seen = BTreeSet::new();
        let denied: Vec<(String, String)> = self
            .observations
            .iter()
            .filter(|o| o.outcome_class == OutcomeClass::AccessDenied && o.identity != new_id)
            .filter(|o| seen.insert(o.surface.clone()))
            .map(|o| (o.surface.clone(), o.raw_evidence_ref.clone()))
            .collect();
        let new_cond = format!("auth:{new_id}");
        for (surface, ev_ref) in denied {
            self.reopen_for_identity(&surface, &new_cond, Some(&new_id), Some(ev_ref), 95);
        }
        self.recompute_frontier_counts();
        if is_ephemeral {
            self.mark_progress(now_ms);
        } else {
            self.mark_milestone(now_ms);
        }
        true
    }

    fn reopen_for_identity(
        &mut self,
        surface: &str,
        condition: &str,
        identity_id: Option<&str>,
        evidence_ref: Option<String>,
        min_priority: u8,
    ) {
        self.reopen_with_outcome_and_vantage(
            surface,
            condition,
            "",
            identity_id,
            OutcomeClass::AccessDenied,
            evidence_ref,
            min_priority,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn reopen_with_outcome_and_vantage(
        &mut self,
        surface: &str,
        condition: &str,
        raw_vantage: &str,
        identity_id: Option<&str>,
        outcome_class: OutcomeClass,
        evidence_ref: Option<String>,
        min_priority: u8,
    ) {
        let Some(norm_surface) = self.resolve_surface_through_tunnels(surface) else {
            return;
        };
        let vantage = normalize_vantage(raw_vantage);
        let prio = min_priority.max(90);
        if let Some(e) = self
            .frontier
            .iter_mut()
            .find(|e| entry_matches_key(e, &norm_surface, condition, &vantage))
        {
            let strategic = identity_id.is_some() || !vantage.is_empty();
            if e.status != FrontierStatus::Reopened {
                if !can_reopen_entry(e.reopen_count, strategic) {
                    return;
                }
                e.reopen_count = e.reopen_count.saturating_add(1);
            }
            e.status = FrontierStatus::Reopened;
            e.reopened_by_identity = identity_id
                .map(str::to_owned)
                .or_else(|| e.reopened_by_identity.take());
            e.priority = e.priority.max(prio);
            e.last_outcome_class = Some(outcome_class);
            if evidence_ref.is_some() {
                e.last_evidence_ref = evidence_ref;
            }
        } else if self.frontier.len() < MAX_FRONTIER_ENTRIES {
            self.frontier.push(FrontierEntry {
                surface: norm_surface,
                condition: condition.to_owned(),
                vantage,
                priority: prio,
                status: FrontierStatus::Reopened,
                reopened_by_identity: identity_id.map(str::to_owned),
                last_outcome_class: Some(outcome_class),
                last_evidence_ref: evidence_ref,
                attempts: 0,
                reopen_count: 1,
            });
        }
    }

    pub fn upsert_frontier(
        &mut self,
        raw_surface: &str,
        raw_cond: &str,
        prio: u8,
        now_ms: u64,
    ) -> bool {
        self.upsert_frontier_with_vantage(raw_surface, raw_cond, "", prio, now_ms)
    }

    pub fn upsert_frontier_with_vantage(
        &mut self,
        raw_surface: &str,
        raw_cond: &str,
        raw_vantage: &str,
        prio: u8,
        now_ms: u64,
    ) -> bool {
        let (created, updated) = self.upsert_frontier_entry_status(
            raw_surface,
            raw_cond,
            raw_vantage,
            prio,
            FrontierStatus::Unexplored,
            now_ms,
        );
        created || updated
    }

    pub fn has_closed_equivalent_code_surface(&self, raw_surface: &str) -> bool {
        let surface = self.normalize_surface(raw_surface);
        if surface.is_empty() || !is_code_surface_ref(&surface) {
            return false;
        }
        self.frontier.iter().any(|e| {
            surfaces_equivalent(&e.surface, &surface)
                && matches!(
                    e.status,
                    FrontierStatus::Explored | FrontierStatus::Deferred | FrontierStatus::Blocked
                )
        })
    }

    /// Inserts or updates a frontier entry keyed by `(surface, vantage)` (preserving legacy
    /// `(surface, condition)` behavior when `vantage` is empty). Cross-format code surfaces
    /// (`code://path#sym` <-> `path::sym`) deduplicate in place across all statuses.
    /// Returns `(created, updated)`.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_frontier_entry_status(
        &mut self,
        raw_surface: &str,
        raw_cond: &str,
        raw_vantage: &str,
        prio: u8,
        status: FrontierStatus,
        now_ms: u64,
    ) -> (bool, bool) {
        self.upsert_frontier_entry_status_with_mode(
            raw_surface,
            raw_cond,
            raw_vantage,
            prio,
            status,
            now_ms,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_frontier_entry_status_with_mode(
        &mut self,
        raw_surface: &str,
        raw_cond: &str,
        raw_vantage: &str,
        prio: u8,
        status: FrontierStatus,
        now_ms: u64,
        mark_activity: bool,
    ) -> (bool, bool) {
        let surface = self.normalize_surface(raw_surface);
        let condition = raw_cond.trim().to_owned();
        let vantage = normalize_vantage(raw_vantage);
        if surface.is_empty() || condition.is_empty() {
            return (false, false);
        }
        if status == FrontierStatus::Unexplored
            && let Some(tcp_hp) = surface.strip_prefix("tcp://")
            && self.is_local_tunnel_host_port(tcp_hp)
        {
            return (false, false);
        }
        let is_terminal = matches!(
            status,
            FrontierStatus::Deferred | FrontierStatus::Blocked | FrontierStatus::Explored
        );
        let is_code = is_code_surface_ref(&surface);

        // Explicit prefix wildcard (`path/*`, `code://path/*`, or `file.sol::*`) transitions
        // matching entries in place without ever inserting a literal `*` frontier entry.
        if let Some(prefix) = surface.strip_suffix('*') {
            if !is_terminal || prefix.is_empty() {
                return (false, false);
            }
            let norm_prefix = normalize_code_match_key(prefix);
            let mut changed = false;
            for e in &mut self.frontier {
                let vantage_ok =
                    vantage.is_empty() || e.vantage == vantage || e.vantage.is_empty();
                let cond_ok = condition == "default" || e.condition == condition;
                let surface_ok = e.surface.starts_with(prefix)
                    || (!norm_prefix.is_empty()
                        && normalize_code_match_key(&e.surface).starts_with(&norm_prefix));
                // Wildcard defer/block only closes open (`Unexplored | Reopened`) entries so
                // bulk directory/file deferral never wipes already-`Explored` coverage progress.
                let status_eligible = if status == FrontierStatus::Explored {
                    e.status != FrontierStatus::Explored
                } else {
                    matches!(e.status, FrontierStatus::Unexplored | FrontierStatus::Reopened)
                };
                if surface_ok && vantage_ok && cond_ok && status_eligible {
                    e.status = status;
                    changed = true;
                }
            }
            if changed {
                self.recompute_frontier_counts();
            }
            return (false, changed);
        }

        // Terminal transitions (`Deferred | Blocked | Explored`) with default condition update
        // all existing matching `(surface, vantage)` entries in place (matching across optional
        // `code://` and `#` vs `::` notation) instead of spawning duplicate `default` rows.
        if is_terminal && condition == "default" {
            let mut matched = false;
            let mut changed = false;
            for e in &mut self.frontier {
                let surface_ok = surfaces_equivalent(&e.surface, &surface);
                let vantage_ok = vantage.is_empty()
                    || e.vantage == vantage
                    || (is_code && e.vantage.is_empty());
                if surface_ok && vantage_ok {
                    matched = true;
                    if prio > e.priority {
                        e.priority = prio;
                        changed = true;
                    }
                    if e.status != status {
                        e.status = status;
                        changed = true;
                    }
                }
            }
            if matched {
                if changed {
                    self.recompute_frontier_counts();
                }
                return (false, changed);
            }
        }

        // Prefer exact `(surface, vantage)` match first (including cross-format code surfaces),
        // then fall back to matching an untagged (`vantage == ""`) code baseline or matching any
        // vantage when the incoming upsert omits `vantage`.
        let existing_idx = self
            .frontier
            .iter()
            .position(|e| {
                entry_matches_key(e, &surface, &condition, &vantage)
                    || (is_code
                        && surfaces_equivalent(&e.surface, &surface)
                        && e.vantage == vantage)
                    || (is_terminal
                        && surfaces_equivalent(&e.surface, &surface)
                        && (vantage.is_empty() || e.vantage == vantage)
                        && (e.condition == "default" || e.condition == condition))
            })
            .or_else(|| {
                if !is_code {
                    return None;
                }
                self.frontier.iter().position(|e| {
                    surfaces_equivalent(&e.surface, &surface)
                        && (vantage.is_empty() || e.vantage.is_empty())
                })
            });

        if let Some(idx) = existing_idx {
            let e = &mut self.frontier[idx];
            // Never regress or mutate an already-closed (`Explored | Deferred | Blocked`) entry
            // when a duplicate `Unexplored` discovery arrives in another URI format.
            if status == FrontierStatus::Unexplored
                && matches!(
                    e.status,
                    FrontierStatus::Explored | FrontierStatus::Deferred | FrontierStatus::Blocked
                )
            {
                return (false, false);
            }
            let mut changed = false;
            if is_code && e.vantage.is_empty() && !vantage.is_empty() {
                e.vantage = vantage;
                changed = true;
            }
            if prio > e.priority {
                e.priority = prio;
                changed = true;
            }
            if status == FrontierStatus::Reopened && e.status != FrontierStatus::Reopened {
                e.status = FrontierStatus::Reopened;
                e.reopen_count = e.reopen_count.saturating_add(1);
                changed = true;
            } else if is_terminal && e.status != status {
                e.status = status;
                changed = true;
            }
            if changed {
                self.recompute_frontier_counts();
            }
            return (false, changed);
        }
        if status == FrontierStatus::Unexplored
            && let Some(tcp_hp) = surface.strip_prefix("tcp://")
            && self.frontier.iter().any(|e| {
                http_surface_to_tcp_key(&e.surface).as_deref() == Some(tcp_hp)
            })
        {
            return (false, false);
        }
        if status == FrontierStatus::Unexplored
            && let Some(bucket) = structural_surface_bucket(&surface)
        {
            let same_bucket_unexplored = self
                .frontier
                .iter()
                .filter(|e| {
                    e.status == FrontierStatus::Unexplored
                        && structural_surface_bucket(&e.surface).as_deref() == Some(bucket.as_str())
                })
                .count();
            if same_bucket_unexplored >= MAX_UNEXPLORED_PER_BUCKET {
                return (false, false);
            }
        }
        if self.frontier.len() >= MAX_FRONTIER_ENTRIES {
            return (false, false);
        }
        let is_pivot_host = condition == "pivot:host";
        let reopen_count = u32::from(status == FrontierStatus::Reopened);
        self.frontier.push(FrontierEntry {
            surface,
            condition,
            vantage,
            priority: prio,
            status,
            reopened_by_identity: None,
            last_outcome_class: None,
            last_evidence_ref: None,
            attempts: 0,
            reopen_count,
        });
        self.recompute_frontier_counts();
        if mark_activity {
            if is_pivot_host {
                self.mark_milestone(now_ms);
            } else if prio >= 70
                && matches!(status, FrontierStatus::Unexplored | FrontierStatus::Reopened)
            {
                self.mark_progress(now_ms);
            }
        }
        (true, false)
    }

    pub fn defer_frontier(
        &mut self,
        raw_surface: &str,
        raw_vantage: &str,
        evidence_ref: Option<String>,
        _now_ms: u64,
    ) -> bool {
        let surface = self.normalize_surface(raw_surface);
        let vantage = normalize_vantage(raw_vantage);
        if surface.is_empty() {
            return false;
        }
        let is_code = is_code_surface_ref(&surface);
        let mut changed = false;
        for e in &mut self.frontier {
            let vantage_ok = vantage.is_empty()
                || e.vantage == vantage
                || (is_code && e.vantage.is_empty());
            if surfaces_equivalent(&e.surface, &surface) && vantage_ok {
                e.status = FrontierStatus::Deferred;
                if let Some(ref ev) = evidence_ref {
                    e.last_evidence_ref = Some(ev.clone());
                }
                changed = true;
            }
        }
        if changed {
            self.recompute_frontier_counts();
        }
        changed
    }

    pub fn block_frontier(
        &mut self,
        raw_surface: &str,
        raw_vantage: &str,
        evidence_ref: Option<String>,
        _now_ms: u64,
    ) -> bool {
        let surface = self.normalize_surface(raw_surface);
        let vantage = normalize_vantage(raw_vantage);
        if surface.is_empty() {
            return false;
        }
        let is_code = is_code_surface_ref(&surface);
        let mut changed = false;
        for e in &mut self.frontier {
            let vantage_ok = vantage.is_empty()
                || e.vantage == vantage
                || (is_code && e.vantage.is_empty());
            if surfaces_equivalent(&e.surface, &surface) && vantage_ok {
                e.status = FrontierStatus::Blocked;
                if let Some(ref ev) = evidence_ref {
                    e.last_evidence_ref = Some(ev.clone());
                }
                changed = true;
            }
        }
        if changed {
            self.recompute_frontier_counts();
        }
        changed
    }

    pub fn reopen_surface(&mut self, raw_surface: &str, priority: u8, now_ms: u64) -> bool {
        let Some(surface) = self.resolve_surface_through_tunnels(raw_surface) else {
            return false;
        };
        let prio = priority.max(90);
        let mut changed = false;
        for e in &mut self.frontier {
            if surfaces_equivalent(&e.surface, &surface)
                && matches!(
                    e.status,
                    FrontierStatus::Explored | FrontierStatus::Deferred | FrontierStatus::Unexplored
                )
                && can_reopen_entry(e.reopen_count, false)
            {
                e.status = FrontierStatus::Reopened;
                e.priority = e.priority.max(prio);
                e.reopen_count = e.reopen_count.saturating_add(1);
                changed = true;
            }
        }
        if !changed && !self.frontier.iter().any(|e| surfaces_equivalent(&e.surface, &surface)) {
            self.reopen_for_identity(&surface, "reopen:semantic", None, None, prio);
            changed = true;
        }
        self.recompute_frontier_counts();
        if changed {
            self.mark_progress(now_ms);
        }
        changed
    }

    /// Applies one of the 5 typed [`ReopenTrigger`] transitions (`Explored | Deferred -> Reopened`),
    /// incrementing `reopen_count` and skipping `Blocked` entries unless reachability expands
    /// (`NewIdentity`, `NewVantage`, `NewSecretOrKey`).
    pub fn apply_reopen_trigger(
        &mut self,
        trigger: ReopenTrigger,
        target_surface: Option<&str>,
        now_ms: u64,
    ) -> usize {
        let norm_target = target_surface
            .map(|s| self.normalize_surface(s))
            .filter(|s| !s.is_empty());
        let mut reopened = 0usize;
        let mut strategic_milestone = false;

        match trigger {
            ReopenTrigger::NewIdentity { identity_id } => {
                let id_norm = normalize_identity_id(&identity_id);
                if !is_valid_identity_id(&id_norm) {
                    return 0;
                }
                let ephemeral = is_ephemeral_identity(&id_norm, "reopen_identity");
                if !self.identities.iter().any(|i| i.id == id_norm) {
                    let step = self.telemetry.total_steps;
                    self.identities.push(IdentityScope {
                        id: id_norm.clone(),
                        label: id_norm.clone(),
                        kind: "reopen_identity".to_owned(),
                        discovered_at_step: step,
                        ephemeral,
                        stale: false,
                    });
                }
                if ephemeral {
                    return 0;
                }
                strategic_milestone = true;
                for e in &mut self.frontier {
                    if let Some(ref ts) = norm_target
                        && !surfaces_equivalent(&e.surface, ts)
                    {
                        continue;
                    }
                    if matches!(
                        e.status,
                        FrontierStatus::Explored
                            | FrontierStatus::Deferred
                            | FrontierStatus::Blocked
                    ) && can_reopen_entry(e.reopen_count, true)
                    {
                        e.status = FrontierStatus::Reopened;
                        e.reopened_by_identity = Some(id_norm.clone());
                        e.reopen_count = e.reopen_count.saturating_add(1);
                        e.priority = e.priority.max(90);
                        reopened += 1;
                    }
                }
            }
            ReopenTrigger::NewVantage { vantage } => {
                let v_norm = normalize_vantage(&vantage);
                if v_norm.is_empty() {
                    return 0;
                }
                strategic_milestone = true;
                let mut surfaces_to_seed = Vec::new();
                for e in &mut self.frontier {
                    if let Some(ref ts) = norm_target
                        && !surfaces_equivalent(&e.surface, ts)
                    {
                        continue;
                    }
                    if !matches!(
                        e.status,
                        FrontierStatus::Explored
                            | FrontierStatus::Deferred
                            | FrontierStatus::Blocked
                    ) || !can_reopen_entry(e.reopen_count, true)
                    {
                        continue;
                    }
                    if e.vantage == v_norm || e.vantage.is_empty() {
                        if e.vantage.is_empty() {
                            e.vantage = v_norm.clone();
                        }
                        e.status = FrontierStatus::Reopened;
                        e.reopen_count = e.reopen_count.saturating_add(1);
                        e.priority = e.priority.max(90);
                        reopened += 1;
                    } else {
                        surfaces_to_seed.push((e.surface.clone(), e.condition.clone(), e.priority.max(90)));
                    }
                }
                for (surf, cond, prio) in surfaces_to_seed {
                    if let Some(existing) = self
                        .frontier
                        .iter_mut()
                        .find(|e| e.surface == surf && e.vantage == v_norm)
                    {
                        if matches!(
                            existing.status,
                            FrontierStatus::Explored
                                | FrontierStatus::Deferred
                                | FrontierStatus::Blocked
                        ) {
                            existing.status = FrontierStatus::Reopened;
                            existing.reopen_count = existing.reopen_count.saturating_add(1);
                            existing.priority = existing.priority.max(prio);
                            reopened += 1;
                        }
                    } else if self.frontier.len() < MAX_FRONTIER_ENTRIES {
                        self.frontier.push(FrontierEntry {
                            surface: surf,
                            condition: cond,
                            vantage: v_norm.clone(),
                            priority: prio,
                            status: FrontierStatus::Reopened,
                            reopened_by_identity: None,
                            last_outcome_class: None,
                            last_evidence_ref: None,
                            attempts: 0,
                            reopen_count: 1,
                        });
                        reopened += 1;
                    }
                }
                if reopened == 0
                    && let Some(ts) = norm_target
                    && self.frontier.len() < MAX_FRONTIER_ENTRIES
                {
                    self.reopen_with_outcome_and_vantage(
                        &ts,
                        "default",
                        &v_norm,
                        None,
                        OutcomeClass::Unknown,
                        None,
                        90,
                    );
                    reopened += 1;
                }
            }
            ReopenTrigger::NewSecretOrKey { key_id } => {
                let tag = key_id.trim();
                strategic_milestone = true;
                for e in &mut self.frontier {
                    if let Some(ref ts) = norm_target
                        && !surfaces_equivalent(&e.surface, ts)
                    {
                        continue;
                    }
                    if matches!(
                        e.status,
                        FrontierStatus::Explored
                            | FrontierStatus::Deferred
                            | FrontierStatus::Blocked
                    ) && can_reopen_entry(e.reopen_count, true)
                    {
                        e.status = FrontierStatus::Reopened;
                        e.reopen_count = e.reopen_count.saturating_add(1);
                        e.priority = e.priority.max(90);
                        if !tag.is_empty() {
                            e.reopened_by_identity = Some(format!("key:{tag}"));
                        }
                        reopened += 1;
                    }
                }
            }
            ReopenTrigger::NewArtifact { artifact_ref } => {
                let art = artifact_ref.trim();
                if !art.is_empty() {
                    let lower = art.to_ascii_lowercase();
                    if !lower.ends_with(".md") && !lower.ends_with(".markdown") {
                        self.record_verified_asset(&format!("artifact:{art}"), now_ms);
                    }
                }
                for e in &mut self.frontier {
                    if let Some(ref ts) = norm_target
                        && !surfaces_equivalent(&e.surface, ts)
                    {
                        continue;
                    }
                    if matches!(e.status, FrontierStatus::Explored | FrontierStatus::Deferred)
                        && can_reopen_entry(e.reopen_count, false)
                    {
                        e.status = FrontierStatus::Reopened;
                        e.reopen_count = e.reopen_count.saturating_add(1);
                        e.priority = e.priority.max(88);
                        reopened += 1;
                    }
                }
            }
            ReopenTrigger::EnvEpochBump { epoch_tag } => {
                let tag = epoch_tag.trim();
                let stale_count = self.mark_ephemeral_identities_stale();
                self.local_tunnels.clear();
                if !tag.is_empty() {
                    self.telemetry.last_env_epoch = Some(tag.to_owned());
                }
                for e in &mut self.frontier {
                    if let Some(ref ts) = norm_target
                        && !surfaces_equivalent(&e.surface, ts)
                    {
                        continue;
                    }
                    if matches!(e.status, FrontierStatus::Explored | FrontierStatus::Deferred)
                        && can_reopen_entry(e.reopen_count, false)
                    {
                        e.status = FrontierStatus::Reopened;
                        e.reopen_count = e.reopen_count.saturating_add(1);
                        e.priority = e.priority.max(88);
                        reopened += 1;
                    }
                }
                reopened = reopened.max(stale_count);
            }
        }

        self.recompute_frontier_counts();
        if reopened > 0 {
            if strategic_milestone {
                self.mark_milestone(now_ms);
            } else {
                self.mark_progress(now_ms);
            }
        }
        reopened
    }

    pub fn record_observation(&mut self, obs: ScopedObservation, now_ms: u64) -> bool {
        self.record_observation_with_vantage(obs, "", now_ms)
    }

    fn observation_condition_matches(
        entry_cond: &str,
        obs_cond: &str,
        auth_cond: &str,
        is_generic_cond: bool,
    ) -> bool {
        entry_cond == obs_cond
            || entry_cond == auth_cond
            || (is_generic_cond && !entry_cond.starts_with("auth:"))
            || matches!(
                entry_cond,
                "default"
                    | "semantic"
                    | "reopen:semantic"
                    | "reopen:reauth"
                    | "bypass:filter"
                    | "service:endpoint"
                    | "transport:tcp"
                    | "evidence"
            )
    }

    fn classify_and_store_observation(
        &mut self,
        obs: &mut ScopedObservation,
        storage_surface: &str,
        skip_unmapped_loopback_obs: bool,
    ) -> bool {
        // Adaptive intermediary/filter detection: 403 (not 401) after prior Success/BlockedByFilter
        // on the same tuple classifies as BlockedByFilter rather than missing authorization.
        if obs.outcome_class == OutcomeClass::AccessDenied
            && obs.outcome_code != Some(401)
            && self.observations.iter().any(|o| {
                o.surface == storage_surface
                    && o.identity == obs.identity
                    && o.condition == obs.condition
                    && matches!(
                        o.outcome_class,
                        OutcomeClass::Success | OutcomeClass::BlockedByFilter
                    )
            })
        {
            obs.outcome_class = OutcomeClass::BlockedByFilter;
        }

        let is_transient = obs.outcome_class == OutcomeClass::TransientError;
        let is_non_progress_outcome = matches!(
            obs.outcome_class,
            OutcomeClass::TransientError | OutcomeClass::NotFound | OutcomeClass::Unknown
        );
        let is_generic_cond = matches!(obs.condition.as_str(), "semantic" | "default");
        let prior_same_tuple = self.observations.iter().find(|e| {
            e.surface == storage_surface
                && e.identity == obs.identity
                && e.condition == obs.condition
        });
        let prior_same_outcome = if is_generic_cond {
            self.observations.iter().any(|e| {
                e.surface == storage_surface
                    && e.identity == obs.identity
                    && e.outcome_class == obs.outcome_class
            })
        } else {
            prior_same_tuple.is_some_and(|e| e.outcome_class == obs.outcome_class)
        };
        let prior_denied_for_identity = if obs.outcome_class == OutcomeClass::AccessDenied {
            self.observations
                .iter()
                .filter(|e| {
                    e.identity == obs.identity && e.outcome_class == OutcomeClass::AccessDenied
                })
                .count()
        } else {
            0
        };
        let novel = !is_non_progress_outcome
            && !prior_same_outcome
            && (obs.outcome_class != OutcomeClass::AccessDenied
                || prior_same_tuple.is_some()
                || prior_denied_for_identity < MAX_ACCESS_DENIED_PROGRESS_PER_IDENTITY);
        let skip_redundant_generic =
            is_generic_cond && prior_same_tuple.is_none() && prior_same_outcome;
        if !skip_redundant_generic && !skip_unmapped_loopback_obs {
            if let Some(e) = self.observations.iter_mut().find(|e| {
                e.surface == storage_surface
                    && e.identity == obs.identity
                    && e.condition == obs.condition
            }) {
                if !is_transient || e.outcome_class == OutcomeClass::TransientError {
                    e.outcome_code = obs.outcome_code;
                    e.outcome_class = obs.outcome_class;
                    e.raw_evidence_ref = obs.raw_evidence_ref.clone();
                    e.observed_at_step = obs.observed_at_step;
                    e.timestamp_ms = obs.timestamp_ms;
                }
            } else {
                if self.observations.len() >= MAX_OBSERVATIONS {
                    let pos = self
                        .observations
                        .iter()
                        .position(|o| {
                            !matches!(
                                o.outcome_class,
                                OutcomeClass::AccessDenied | OutcomeClass::BlockedByFilter
                            )
                        })
                        .unwrap_or(0);
                    self.observations.remove(pos);
                }
                let mut stored = obs.clone();
                stored.surface = storage_surface.to_owned();
                self.observations.push(stored);
            }
        }
        novel
    }

    fn sync_direct_frontier_entries(
        &mut self,
        obs: &ScopedObservation,
        vantage: &str,
        auth_cond: &str,
        is_generic_cond: bool,
        is_transient: bool,
    ) -> (bool, bool) {
        let mut matched = false;
        let mut closed_existing = false;
        for e in &mut self.frontier {
            let vantage_matches = vantage.is_empty() || e.vantage == vantage;
            if e.surface == obs.surface
                && vantage_matches
                && Self::observation_condition_matches(
                    &e.condition,
                    &obs.condition,
                    auth_cond,
                    is_generic_cond,
                )
            {
                matched = true;
                e.attempts = e.attempts.saturating_add(1);
                e.last_outcome_class = Some(obs.outcome_class);
                e.last_evidence_ref = Some(obs.raw_evidence_ref.clone());
                if !is_transient
                    && !(e.condition == "bypass:filter"
                        && obs.outcome_class == OutcomeClass::BlockedByFilter)
                    && matches!(e.status, FrontierStatus::Unexplored | FrontierStatus::Reopened)
                {
                    e.status = FrontierStatus::Explored;
                    closed_existing = true;
                }
            }
        }
        if !is_transient
            && let Some(tcp_hp) = http_surface_to_tcp_key(&obs.surface)
        {
            let tcp_surface = format!("tcp://{tcp_hp}");
            for e in &mut self.frontier {
                if e.surface == tcp_surface
                    && matches!(e.status, FrontierStatus::Unexplored | FrontierStatus::Reopened)
                {
                    e.status = FrontierStatus::Explored;
                    e.attempts = e.attempts.saturating_add(1);
                    e.last_outcome_class = Some(obs.outcome_class);
                    e.last_evidence_ref = Some(obs.raw_evidence_ref.clone());
                    closed_existing = true;
                }
            }
        }
        (matched, closed_existing)
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_mapped_remote_frontier(
        &mut self,
        obs: &ScopedObservation,
        remote_hp: &str,
        vantage: &str,
        auth_cond: &str,
        is_generic_cond: bool,
        is_local_tunnel_tcp: bool,
    ) -> bool {
        let norm_remote_tcp = self.normalize_surface(&format!("tcp://{remote_hp}"));
        let norm_remote_tcp_hp = norm_remote_tcp
            .strip_prefix("tcp://")
            .unwrap_or(remote_hp)
            .to_owned();
        let obs_http_path = http_surface_path(&obs.surface);
        let mut remote_tcp_matched = false;
        let mut synced_remote_closed = false;

        for e in &mut self.frontier {
            let vantage_matches = vantage.is_empty() || e.vantage == vantage;
            let cond_matches = Self::observation_condition_matches(
                &e.condition,
                &obs.condition,
                auth_cond,
                is_generic_cond,
            );
            if e.surface == norm_remote_tcp {
                remote_tcp_matched = true;
                e.attempts = e.attempts.saturating_add(1);
                e.last_outcome_class = Some(obs.outcome_class);
                e.last_evidence_ref = Some(obs.raw_evidence_ref.clone());
                if matches!(e.status, FrontierStatus::Unexplored | FrontierStatus::Reopened) {
                    e.status = FrontierStatus::Explored;
                    synced_remote_closed = true;
                }
            } else if http_surface_to_tcp_key(&e.surface).as_deref()
                == Some(norm_remote_tcp_hp.as_str())
            {
                let entry_path = http_surface_path(&e.surface).unwrap_or("/");
                let exact_path_match =
                    obs_http_path == Some(entry_path) && vantage_matches && cond_matches;
                let root_origin_match = obs_http_path.is_some()
                    && obs.outcome_class != OutcomeClass::NotFound
                    && entry_path == "/"
                    && e.status == FrontierStatus::Unexplored
                    && vantage_matches;
                if exact_path_match || root_origin_match {
                    e.attempts = e.attempts.saturating_add(1);
                    e.last_outcome_class = Some(obs.outcome_class);
                    e.last_evidence_ref = Some(obs.raw_evidence_ref.clone());
                    if matches!(e.status, FrontierStatus::Unexplored | FrontierStatus::Reopened) {
                        e.status = FrontierStatus::Explored;
                        synced_remote_closed = true;
                    }
                }
            }
        }
        if is_local_tunnel_tcp
            && !remote_tcp_matched
            && obs.outcome_class != OutcomeClass::NotFound
            && self.frontier.len() < MAX_FRONTIER_ENTRIES
        {
            self.frontier.push(FrontierEntry {
                surface: norm_remote_tcp,
                condition: "transport:tcp".to_owned(),
                vantage: vantage.to_owned(),
                priority: 65,
                status: FrontierStatus::Explored,
                reopened_by_identity: None,
                last_outcome_class: Some(obs.outcome_class),
                last_evidence_ref: Some(obs.raw_evidence_ref.clone()),
                attempts: 1,
                reopen_count: 0,
            });
        }
        synced_remote_closed
    }

    fn apply_access_reopens(
        &mut self,
        obs: &ScopedObservation,
        storage_surface: &str,
        vantage: &str,
    ) {
        if obs.outcome_class == OutcomeClass::AccessDenied {
            let others: Vec<String> = self
                .identities
                .iter()
                .filter(|id| {
                    !id.stale && !id.ephemeral && id.id != obs.identity && id.id != "anonymous"
                })
                .map(|id| id.id.clone())
                .collect();
            for other in others {
                if !self
                    .observations
                    .iter()
                    .any(|o| o.surface == storage_surface && o.identity == other)
                {
                    self.reopen_for_identity(
                        storage_surface,
                        &format!("auth:{other}"),
                        Some(&other),
                        Some(obs.raw_evidence_ref.clone()),
                        95,
                    );
                }
            }
        } else if obs.outcome_class == OutcomeClass::BlockedByFilter {
            self.reopen_with_outcome_and_vantage(
                storage_surface,
                "bypass:filter",
                vantage,
                Some(&obs.identity),
                OutcomeClass::BlockedByFilter,
                Some(obs.raw_evidence_ref.clone()),
                92,
            );
        }
    }

    pub fn record_observation_with_vantage(
        &mut self,
        mut obs: ScopedObservation,
        raw_vantage: &str,
        now_ms: u64,
    ) -> bool {
        obs.surface = self.normalize_surface(&obs.surface);
        obs.identity = normalize_identity_id(&obs.identity);
        if obs.identity.is_empty() {
            obs.identity = "anonymous".to_owned();
        }
        obs.condition = obs.condition.trim().to_owned();
        if obs.condition.is_empty() {
            obs.condition = "default".to_owned();
        }
        if obs.surface.is_empty() {
            return false;
        }
        let vantage = normalize_vantage(raw_vantage);
        let local_tunnel_hp = surface_to_host_port(&obs.surface)
            .filter(|hp| self.is_local_tunnel_host_port(hp));
        let mapped_remote_hp = local_tunnel_hp
            .as_deref()
            .and_then(|hp| self.resolve_local_tunnel_remote(hp))
            .map(str::to_owned);
        let is_local_tunnel_tcp = obs.surface.starts_with("tcp://") && local_tunnel_hp.is_some();
        let storage_surface = mapped_remote_hp
            .as_deref()
            .map(|rem_hp| map_surface_to_remote(&obs.surface, rem_hp, &self.primary_hosts))
            .unwrap_or_else(|| obs.surface.clone());
        let skip_unmapped_loopback_obs = local_tunnel_hp.is_some() && mapped_remote_hp.is_none();

        let novel =
            self.classify_and_store_observation(&mut obs, &storage_surface, skip_unmapped_loopback_obs);
        let is_transient = obs.outcome_class == OutcomeClass::TransientError;
        let is_generic_cond = matches!(obs.condition.as_str(), "semantic" | "default");
        let auth_cond = format!("auth:{}", obs.identity);

        let (matched, closed_existing) = self.sync_direct_frontier_entries(
            &obs,
            &vantage,
            &auth_cond,
            is_generic_cond,
            is_transient,
        );
        let synced_remote_closed = if !is_transient
            && let Some(ref remote_hp) = mapped_remote_hp
        {
            self.sync_mapped_remote_frontier(
                &obs,
                remote_hp,
                &vantage,
                &auth_cond,
                is_generic_cond,
                is_local_tunnel_tcp,
            )
        } else {
            false
        };
        if !matched
            && local_tunnel_hp.is_none()
            && obs.outcome_class != OutcomeClass::NotFound
            && self.frontier.len() < MAX_FRONTIER_ENTRIES
        {
            self.frontier.push(FrontierEntry {
                surface: obs.surface.clone(),
                condition: obs.condition.clone(),
                vantage: vantage.clone(),
                priority: 75,
                status: if is_transient {
                    FrontierStatus::Unexplored
                } else {
                    FrontierStatus::Explored
                },
                reopened_by_identity: None,
                last_outcome_class: Some(obs.outcome_class),
                last_evidence_ref: Some(obs.raw_evidence_ref.clone()),
                attempts: 1,
                reopen_count: 0,
            });
        }
        if !skip_unmapped_loopback_obs {
            self.apply_access_reopens(&obs, &storage_surface, &vantage);
        }
        self.recompute_frontier_counts();
        let can_advance_via_closure = matches!(
            obs.outcome_class,
            OutcomeClass::Success | OutcomeClass::ValidationError
        );
        let progressed =
            novel || ((closed_existing || synced_remote_closed) && can_advance_via_closure);
        if progressed {
            self.mark_progress(now_ms);
        }
        progressed
    }

    pub fn record_verified_asset(&mut self, raw_asset: &str, now_ms: u64) -> bool {
        self.record_verified_asset_with_mode(raw_asset, now_ms, true)
    }

    pub fn record_verified_asset_with_mode(
        &mut self,
        raw_asset: &str,
        now_ms: u64,
        mark_activity: bool,
    ) -> bool {
        let asset = raw_asset.trim();
        if asset.is_empty()
            || is_synthetic_step_asset(asset)
            || self.verified_assets.iter().any(|a| a == asset)
            || self.verified_assets.len() >= MAX_VERIFIED_ASSETS
        {
            return false;
        }
        self.verified_assets.push(asset.to_owned());
        if mark_activity && !asset.starts_with("artifact:") {
            self.mark_progress(now_ms);
        }
        true
    }

    pub fn update_verified_goals(
        &mut self,
        reported: Option<usize>,
        all_solved: bool,
        now_ms: u64,
    ) -> bool {
        let mut next = self.telemetry.verified_goals;
        if let Some(val) = reported {
            next = next.max(val);
        }
        if all_solved && self.telemetry.target_goals > 0 {
            next = next.max(self.telemetry.target_goals);
        }
        if next > self.telemetry.verified_goals {
            self.telemetry.verified_goals = next;
            self.telemetry.consecutive_goal_rejections = 0;
            self.mark_milestone(now_ms);
            true
        } else {
            false
        }
    }

    pub fn record_goal_rejection(&mut self, count: u32) {
        if count > 0 {
            self.telemetry.consecutive_goal_rejections = self
                .telemetry
                .consecutive_goal_rejections
                .saturating_add(count);
        }
    }

    pub fn surface_total_attempts(&self, surface: &str) -> u32 {
        self.frontier
            .iter()
            .filter(|e| surfaces_equivalent(&e.surface, surface))
            .fold(0u32, |acc, e| acc.saturating_add(e.attempts))
    }

    /// Formats a bounded summary of already-exhausted high-attempt surfaces and recently
    /// delivered advisor guidance for external reasoning supervisors.
    pub fn format_supervisor_constraints(&self, max_chars: usize) -> Option<String> {
        let mut by_surface: BTreeMap<String, (u32, Option<OutcomeClass>)> = BTreeMap::new();
        for f in &self.frontier {
            if f.attempts == 0 {
                continue;
            }
            let entry = by_surface
                .entry(f.surface.clone())
                .or_insert((0, f.last_outcome_class));
            entry.0 = entry.0.saturating_add(f.attempts);
            if f.last_outcome_class.is_some() {
                entry.1 = f.last_outcome_class;
            }
        }
        let mut high_attempt: Vec<(String, u32, Option<OutcomeClass>)> = by_surface
            .into_iter()
            .filter(|(_, (att, _))| *att >= 3)
            .map(|(surf, (att, oc))| (surf, att, oc))
            .collect();
        high_attempt.sort_by_key(|(_, att, _)| std::cmp::Reverse(*att));

        let delivered_advice: Vec<&AdvisorHypothesis> = self
            .pending_advice
            .iter()
            .rev()
            .filter(|h| h.delivered && !h.summary.trim().is_empty())
            .take(2)
            .collect();

        if high_attempt.is_empty() && delivered_advice.is_empty() {
            return None;
        }

        let mut out = String::new();
        if !high_attempt.is_empty() {
            out.push_str(
                "High-Attempt Surfaces (already hammered without verified goal — do NOT steer back to repeat these):\n",
            );
            for (surf, att, oc) in high_attempt.into_iter().take(8) {
                let oc_s = oc.map_or("unknown", OutcomeClass::as_str);
                out.push_str(&format!("- {surf} (total_attempts={att}, last={oc_s})\n"));
            }
        }
        if !delivered_advice.is_empty() {
            out.push_str("Active Strategic Advisor Guidance:\n");
            for h in delivered_advice {
                let clipped: String = h.summary.trim().chars().take(220).collect();
                out.push_str(&format!("- [{}] {clipped}\n", h.id));
            }
        }
        let trimmed = out.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(max_chars).collect())
        }
    }

    pub fn prioritized_open_frontier(&self, limit: usize) -> Vec<&FrontierEntry> {
        let mut items: Vec<(&FrontierEntry, u32)> = self
            .frontier
            .iter()
            .filter(|e| matches!(e.status, FrontierStatus::Reopened | FrontierStatus::Unexplored))
            .map(|e| (e, self.surface_total_attempts(&e.surface)))
            .collect();
        items.sort_by(|(a, a_tot), (b, b_tot)| {
            let a_exhausted = *a_tot >= 6;
            let b_exhausted = *b_tot >= 6;
            let a_eff_prio = a.priority.saturating_sub((*a_tot).min(12).saturating_mul(3) as u8);
            let b_eff_prio = b.priority.saturating_sub((*b_tot).min(12).saturating_mul(3) as u8);
            a_exhausted
                .cmp(&b_exhausted)
                .then_with(|| {
                    u8::from(b.status == FrontierStatus::Reopened)
                        .cmp(&u8::from(a.status == FrontierStatus::Reopened))
                })
                .then_with(|| b_eff_prio.cmp(&a_eff_prio))
                .then_with(|| a_tot.cmp(b_tot))
                .then_with(|| a.attempts.cmp(&b.attempts))
                .then_with(|| a.surface.cmp(&b.surface))
                .then_with(|| a.vantage.cmp(&b.vantage))
        });
        items.truncate(limit);
        items.into_iter().map(|(e, _)| e).collect()
    }

    pub fn hud_snapshot(&self) -> RadixHudSnapshot {
        let open = self.prioritized_open_frontier(1);
        let uncovered_high_priority = self
            .frontier
            .iter()
            .filter(|e| {
                e.status == FrontierStatus::Reopened
                    || (e.status == FrontierStatus::Unexplored && e.priority >= 70)
            })
            .count();
        let reopen_candidates = self
            .frontier
            .iter()
            .filter(|e| e.status == FrontierStatus::Reopened)
            .count();
        RadixHudSnapshot {
            covered: self.telemetry.frontier_covered,
            total: self.telemetry.frontier_total,
            uncovered_high_priority,
            reopen_candidates,
            stage: self.telemetry.stage,
            next_priority_target: open.first().map(|e| {
                if e.vantage.is_empty() {
                    format!("{} [{}]", e.surface, e.condition)
                } else {
                    format!("{} [{} @ {}]", e.surface, e.condition, e.vantage)
                }
            }),
            verified_goals: self.telemetry.verified_goals,
            target_goals: self.telemetry.target_goals,
            progress_epoch: self.telemetry.progress_epoch,
            yield_requested: self.telemetry.yield_requested,
        }
    }

    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(&json)?;
        tmp.flush()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    pub fn load_if_exists(path: &Path) -> std::io::Result<Option<Self>> {
        if !path.is_file() {
            return Ok(None);
        }
        let mut state: Self =
            serde_json::from_str(&fs::read_to_string(path)?).map_err(std::io::Error::other)?;
        if state.schema_version < RADIX_STATE_SCHEMA_VERSION {
            state.schema_version = RADIX_STATE_SCHEMA_VERSION;
        }
        for entry in &mut state.frontier {
            entry.vantage = normalize_vantage(&entry.vantage);
        }
        state.recompute_frontier_counts();
        Ok(Some(state))
    }
}
