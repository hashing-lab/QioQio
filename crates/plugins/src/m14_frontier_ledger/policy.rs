//! Domain-agnostic priority decay, fine-grained scope deduplication, zero-entropy prefix
//! damping lookup, and two-phase wave scheduling for `M14` (`FrontierMatrix`).

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use qioqio_core::AgentId;
use qioqio_core::{EventId, EventLog, EventPayload};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m04_state_blackboard::ledger::verify_evidence_event;

use super::carrier::{normalize_local_carrier_path, strip_local_locator_scheme};
use super::dimensions::{
    AnalysisAspect, WaitCondition, canonicalize_surface_key_structural, extract_target_host,
    hosts_match, normalize_host_key, strip_default_port_for_scheme,
};
use super::governance::{AssetLeaseRecord, AssetStatus, PrefixDampingRecord};
use super::lease_host::AssetLeaseKind;
use super::ledger::{EvidenceKind, EvidenceRecord, ReopenScope, evidence_storage_key};
use super::matrix::{
    DECOY_FLOOR, FrontierCell, FrontierCellState, FrontierCellUpdate, FrontierTrust,
    FrontierUpdateKind, INFERRED_PRIORITY,
};

/// Exponential priority decay factor per consecutive zero-gain `ScopedTried` attempt.
pub const EXPONENTIAL_DECAY_BASE: f64 = 0.25;
/// Exponential priority decay factor per consecutive `EnvError` retry so timed-out or flaky
/// surfaces defer behind fresh uncovered cells instead of monopolizing queue head.
pub const ENV_ERROR_DECAY_BASE: f64 = 0.5;
/// Positive priority floor so decayed expandable cells defer behind uncovered cells without eviction.
pub const MIN_DECAYED_PRIORITY: f64 = 0.005;
/// Priority boost applied to `ReopenCandidate` cells so newly evidence-backed targets jump to head.
pub const REOPEN_PRIORITY_BONUS: f64 = 0.15;
/// Strict upper bound on effective priority across all factors (`B + M_causal + L_prereq + Q_struct`).
pub const MAX_EFFECTIVE_PRIORITY: f64 = 2.50;
/// Upper bound on causal evidence & breakthrough momentum (`E_link + M_break + R_reopen`).
pub const MAX_CAUSAL_BONUS: f64 = 0.55;
/// Upper bound on revocable prerequisite boost leases (`L_prereq`).
pub const MAX_PREREQ_LEASE_BONUS: f64 = 0.25;
/// Default version TTL for privilege/reachability prerequisite boost leases.
pub const PREREQ_BOOST_TTL_VERSIONS: u64 = 60;
/// Single summary projection key storing ranked queue breakdowns without mutating per-cell rows.
pub const QUEUE_SNAPSHOT_KEY: &str = "frontier/meta/queue_snapshot";

/// Deterministic FNV-1a 64-bit hash used to break priority ties without ASCII alphabetical bias.
pub fn fnv1a_64(input: &str) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    for &b in input.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Explicit intrinsic value tier for a frontier cell, decoupled from transient heuristics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriorityTier {
    #[serde(alias = "defer", alias = "deprioritized")]
    Deferred = 0,
    #[serde(alias = "p3")]
    Low = 1,
    #[default]
    #[serde(alias = "default", alias = "medium", alias = "p2")]
    Normal = 2,
    #[serde(alias = "p1")]
    High = 3,
    #[serde(alias = "urgent", alias = "p0")]
    Critical = 4,
}

impl PriorityTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deferred => "deferred",
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    pub fn base_score(self) -> f64 {
        match self {
            Self::Critical => 1.40,
            Self::High => 1.15,
            Self::Normal => 1.00,
            Self::Low => 0.75,
            Self::Deferred => 0.35,
        }
    }
}

/// Typed reason for a revocable, version-bounded [`PriorityBoostLease`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoostReason {
    UnblockPrivilege,
    UnblockReachability,
    OrthogonalAspectPivot,
    DeepReplanPivot,
}

impl BoostReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnblockPrivilege => "unblock_privilege",
            Self::UnblockReachability => "unblock_reachability",
            Self::OrthogonalAspectPivot => "orthogonal_aspect_pivot",
            Self::DeepReplanPivot => "deep_replan_pivot",
        }
    }
}

/// Revocable, TTL-bounded temporary priority boost lease attached to a candidate cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PriorityBoostLease {
    pub reason: BoostReason,
    /// Specific waiting/exhausted cell key that owns this lease (for real-time validity & instant reclamation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_for_key: Option<String>,
    /// Optional target host scope for host-wide reclamation when waiters unblock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_host: Option<String>,
    /// Bounded bonus before exponential version decay (`<= 0.25`).
    pub bonus: f64,
    pub granted_at_version: u64,
    /// Version lifetime after which the lease expires automatically (`0` disables TTL).
    pub ttl_versions: u64,
}

/// Inserts or updates a deduplicated [`PriorityBoostLease`] in `leases`.
pub fn upsert_boost_lease(leases: &mut Vec<PriorityBoostLease>, lease: PriorityBoostLease) {
    if let Some(existing) = leases.iter_mut().find(|l| {
        l.reason == lease.reason
            && l.granted_for_key == lease.granted_for_key
            && l.target_host == lease.target_host
    }) {
        *existing = lease;
    } else {
        leases.push(lease);
    }
}

/// Full auditable multi-factor priority decomposition for a single [`FrontierCell`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PriorityBreakdown {
    pub effective_priority: f64,
    pub dispatch_tier: u8,
    pub intrinsic_base: f64,
    pub evidence_bonus: f64,
    pub breakthrough_momentum: f64,
    pub reopen_bonus: f64,
    pub prereq_lease_bonus: f64,
    pub structural_spec: f64,
    pub attempt_decay: f64,
    pub prefix_damping: f64,
    pub stem_saturation: f64,
    #[serde(default)]
    pub computed_at_version: u64,
}

/// Single-key summary projection persisted at [`QUEUE_SNAPSHOT_KEY`] so UIs and runners read the
/// exact scheduler priority breakdown without mutating per-cell ledger versions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QueuePrioritySnapshot {
    pub ledger_version: u64,
    pub breakthrough_version: u64,
    pub cells: BTreeMap<String, PriorityBreakdown>,
}

/// Read-only context supplying cross-cell, evidence, asset-lease, and prefix state to the
/// multi-factor frontier priority scorer.
#[derive(Clone, Debug, Default)]
pub struct FrontierScoringContext {
    pub current_version: u64,
    pub breakthrough_version: u64,
    pub prefix_map: BTreeMap<String, PrefixDampingRecord>,
    pub evidence_by_id: HashMap<String, EvidenceRecord>,
    pub active_waiting_cell_keys: HashSet<String>,
    pub active_waiting_privilege_hosts: HashSet<String>,
    pub active_waiting_reachability_hosts: HashSet<String>,
    pub privilege_blocked_surfaces: HashSet<String>,
    pub stem_explored_counts: HashMap<String, usize>,
    pub prefix_zero_gain_counts: HashMap<(String, String), usize>,
    /// Number of non-expired active [`AssetLeaseRecord`] entries contributing healthy context.
    pub healthy_active_lease_count: usize,
}

impl FrontierScoringContext {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn with_prefix_map(prefix_map: &BTreeMap<String, PrefixDampingRecord>) -> Self {
        Self {
            prefix_map: prefix_map.clone(),
            ..Self::default()
        }
    }

    pub fn build(
        cells: &[FrontierCell],
        evidence: &[EvidenceRecord],
        assets: &[AssetLeaseRecord],
        prefix_map: &BTreeMap<String, PrefixDampingRecord>,
        current_version: u64,
    ) -> Self {
        Self::build_at(cells, evidence, assets, prefix_map, current_version, Utc::now())
    }

    pub fn build_at(
        cells: &[FrontierCell],
        evidence: &[EvidenceRecord],
        assets: &[AssetLeaseRecord],
        prefix_map: &BTreeMap<String, PrefixDampingRecord>,
        current_version: u64,
        now: DateTime<Utc>,
    ) -> Self {
        let mut max_ver = current_version;
        let mut breakthrough_version = 0u64;
        let mut healthy_active_lease_count = 0usize;
        let mut evidence_by_id = HashMap::new();

        for rec in evidence {
            if !rec.status.eq_ignore_ascii_case("active") {
                continue;
            }
            max_ver = max_ver.max(rec.ledger_version);
            if rec.kind == EvidenceKind::InterestingPrimitive
                && rec.reopen_scope != ReopenScope::None
            {
                breakthrough_version = breakthrough_version.max(rec.ledger_version);
            }
            evidence_by_id.insert(rec.id.clone(), rec.clone());
            evidence_by_id.insert(rec.key.clone(), rec.clone());
            evidence_by_id.insert(evidence_storage_key(&rec.key), rec.clone());
        }

        for asset in assets {
            if asset.status != AssetStatus::Active || asset.is_expired_at(now) {
                continue;
            }
            healthy_active_lease_count = healthy_active_lease_count.saturating_add(1);
            max_ver = max_ver.max(asset.ledger_version);
            let kind = asset
                .lease_kind
                .unwrap_or_else(|| AssetLeaseKind::from_kind_str(&asset.kind));
            if kind.is_privilege_provider() || kind.is_reachability_provider() {
                breakthrough_version = breakthrough_version.max(asset.ledger_version);
            }
        }

        let mut active_waiting_cell_keys = HashSet::new();
        let mut active_waiting_privilege_hosts = HashSet::new();
        let mut active_waiting_reachability_hosts = HashSet::new();
        let mut privilege_blocked_surfaces = HashSet::new();
        let mut stem_explored_counts: HashMap<String, usize> = HashMap::new();
        let mut prefix_zero_gain_counts: HashMap<(String, String), usize> = HashMap::new();

        for cell in cells {
            max_ver = max_ver
                .max(cell.ledger_version)
                .max(cell.created_at_version)
                .max(cell.reopened_at_version);
            let stem = normalize_surface_identity(&cell.surface_key);
            if cell.wait_condition.is_waiting() {
                active_waiting_cell_keys.insert(cell.cell_key.clone());
                match &cell.wait_condition {
                    WaitCondition::AwaitingHigherPrivilege { target_host } => {
                        privilege_blocked_surfaces.insert(stem.clone());
                        active_waiting_privilege_hosts.insert(normalize_host_key(target_host));
                    }
                    WaitCondition::AwaitingReachability { target_host } => {
                        active_waiting_reachability_hosts.insert(normalize_host_key(target_host));
                    }
                    WaitCondition::None
                    | WaitCondition::AwaitingRebind { .. }
                    | WaitCondition::AwaitingOrthogonalAspect { .. } => {}
                }
            }
            if cell.state.is_covered()
                || cell.zero_gain_streak > 0
                || cell.wait_condition.is_waiting()
            {
                *stem_explored_counts.entry(stem).or_insert(0) += 1;
            }
            if cell.zero_gain_streak > 0
                && !cell.path_prefix.is_empty()
                && cell.path_prefix != "/"
            {
                let host_k = extract_target_host(&cell.surface_key).unwrap_or_default();
                *prefix_zero_gain_counts
                    .entry((host_k, cell.path_prefix.clone()))
                    .or_insert(0) += 1;
            }
        }

        Self {
            current_version: max_ver,
            breakthrough_version,
            prefix_map: prefix_map.clone(),
            evidence_by_id,
            active_waiting_cell_keys,
            active_waiting_privilege_hosts,
            active_waiting_reachability_hosts,
            privilege_blocked_surfaces,
            stem_explored_counts,
            prefix_zero_gain_counts,
            healthy_active_lease_count,
        }
    }

    pub fn lookup_evidence(&self, ev_id: &str) -> Option<&EvidenceRecord> {
        let trimmed = ev_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.evidence_by_id
            .get(trimmed)
            .or_else(|| self.evidence_by_id.get(&evidence_storage_key(trimmed)))
    }
}

pub(crate) fn default_expandable_true() -> bool {
    true
}

/// Morphological classifier exempting static non-parameterized leaf segments (pure ASCII letters
/// and underscores, `<= 24` chars, zero digits/UUIDs/hashes) from dynamic sibling prefix damping.
/// Uses pure syntax instead of domain-specific wordlists.
pub(crate) fn is_fixed_action_leaf(surface_key: &str) -> bool {
    let cand = surface_key
        .trim()
        .split_once(' ')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(surface_key.trim());
    let path_only = cand.split(['?', '#']).next().unwrap_or(cand);
    let stem = path_only
        .rsplit('/')
        .find(|s| !s.is_empty())
        .map(|seg| seg.split('.').next().unwrap_or(seg))
        .unwrap_or("");
    !stem.is_empty()
        && stem.len() <= 24
        && stem.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
}

/// Extracts a normalized URI/module namespace prefix for isomorphic subtree damping.
pub fn derive_path_prefix(surface_key: &str) -> String {
    let trimmed = surface_key.trim();
    let candidate = trimmed
        .split_once(' ')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(trimmed);
    let path_only = candidate.split(['?', '#']).next().unwrap_or(candidate);

    if let Some((module, _symbol)) = path_only.split_once("::") {
        return module.trim().to_owned();
    }

    if path_only.starts_with('/') {
        let segs: Vec<&str> = path_only.split('/').filter(|s| !s.is_empty()).collect();
        return match segs.len() {
            0 => "/".to_owned(),
            1 => format!("/{}", segs[0]),
            _ => format!("/{}", segs[..segs.len() - 1].join("/")),
        };
    }

    if let Some(after_scheme) = path_only.split("://").nth(1) {
        if let Some((_, tail)) = after_scheme.split_once('/') {
            return derive_path_prefix(&format!("/{tail}"));
        }
        return after_scheme.to_owned();
    }

    path_only.to_owned()
}

pub(crate) fn matching_prefix_multiplier(
    path_prefix: &str,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> f64 {
    if let Some(rec) = prefix_map.get(path_prefix) {
        return rec.weight_multiplier;
    }
    let mut best_len = 0usize;
    let mut best_mult = 1.0_f64;
    for (prefix, rec) in prefix_map {
        if !prefix.is_empty()
            && path_prefix.starts_with(prefix)
            && (path_prefix.len() == prefix.len()
                || path_prefix.as_bytes().get(prefix.len()) == Some(&b'/'))
            && prefix.len() > best_len
        {
            best_len = prefix.len();
            best_mult = rec.weight_multiplier;
        }
    }
    best_mult
}

/// Pure RFC-3986 structural canonicalization for a frontier `surface_key` (zero domain words
/// or parameter-name blacklists). Delegates to [`canonicalize_surface_key_structural`].
pub fn canonicalize_surface_key(surface_key: &str) -> String {
    canonicalize_surface_key_structural(surface_key)
}

/// Normalizes a surface key into a canonical comparison identity using pure URI/path syntax
/// (zero domain keyword lists) so concurrent wave selection avoids dispatching two workers
/// onto aliases of the same endpoint in one wave while preserving distinct `authority`
/// (`host[:port]`) across multi-host topologies.
pub fn normalize_surface_identity(surface_key: &str) -> String {
    let trimmed = surface_key.trim();
    let stripped = if let Some((head, rest)) = trimmed.split_once(' ') {
        let rest_t = rest.trim();
        if !head.is_empty()
            && head.chars().all(|c| c.is_ascii_uppercase())
            && (rest_t.starts_with('/') || rest_t.contains("://"))
        {
            rest_t
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    let (local_body, had_local_scheme) = strip_local_locator_scheme(stripped);
    if had_local_scheme {
        let before_frag = local_body.split(['?', '#']).next().unwrap_or(local_body);
        return normalize_local_carrier_path(before_frag).to_ascii_lowercase();
    }
    let mut s = stripped.to_ascii_lowercase();
    if let Some((scheme, after_scheme)) = s.split_once("://") {
        let path_part = after_scheme.split(['?', '#']).next().unwrap_or(after_scheme);
        let stripped_port = if let Some((auth, tail)) = path_part.split_once('/') {
            let auth_clean = strip_default_port_for_scheme(scheme, auth);
            format!("{auth_clean}/{tail}")
        } else {
            strip_default_port_for_scheme(scheme, path_part).to_owned()
        };
        s = stripped_port;
    }
    let path_only = s.split(['?', '#']).next().unwrap_or(&s);
    if !stripped.contains("://") && !stripped.contains("::") {
        let norm = normalize_local_carrier_path(path_only);
        if !norm.is_empty() {
            return norm;
        }
    }
    let no_trail = path_only.trim_end_matches('/');
    if no_trail.is_empty() && path_only.starts_with('/') {
        "/".to_owned()
    } else {
        no_trail.to_owned()
    }
}

/// Hard per-cell cap on Synthesizer / causal-evidence reopens to guarantee bounded convergence.
pub const MAX_CELL_REOPENS: u8 = 2;

/// Typed justification required to seal a cell as `HardClosed` when the anti-false-disproof
/// discipline is enabled. Defaults to `BoundedSample` (fail-closed: a partial probe miss cannot
/// unilaterally seal a surface).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosureProofKind {
    /// Partial/heuristic sample probe yielded zero hits (default; soft-demote only).
    #[default]
    #[serde(alias = "bounded", alias = "partial", alias = "sample")]
    BoundedSample,
    /// Target surface/route/handler/entity structurally does not exist or was replaced/rotated.
    #[serde(alias = "structural", alias = "absent", alias = "not_present")]
    StructuralAbsence,
    /// Finite closed input domain was exhaustively evaluated with zero hits.
    #[serde(alias = "exhaustive", alias = "complete")]
    ExhaustiveDomain,
    /// Directly contradicted by an active verified invariant / lifecycle completion (e.g. solved).
    #[serde(alias = "invariant", alias = "contradicted", alias = "lifecycle")]
    ContradictedByInvariant,
}

impl ClosureProofKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BoundedSample => "bounded_sample",
            Self::StructuralAbsence => "structural_absence",
            Self::ExhaustiveDomain => "exhaustive_domain",
            Self::ContradictedByInvariant => "contradicted_by_invariant",
        }
    }

    /// Returns `true` when this proof kind justifies sealing a cell as `HardClosed`.
    pub fn allows_hard_close(self) -> bool {
        !matches!(self, Self::BoundedSample)
    }
}

/// Who sealed a `HardClosed` cell (used to keep alias merges permanently sealed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosureOrigin {
    #[default]
    Worker,
    Synthesizer,
    MergeAlias,
}

impl ClosureOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Synthesizer => "synthesizer",
            Self::MergeAlias => "merge_alias",
        }
    }
}

/// Typed execution disposition reported by a probe so false-negative `HardClosed` guardrails
/// operate on explicit structure rather than scanning stdout strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeDisposition {
    /// Target surface actually processed the probe request.
    #[default]
    TargetEvaluated,
    /// Rejected at gateway/schema/WAF layer before reaching target logic (e.g. missing header/format).
    RejectedByGateway,
    /// Local tool/CLI invocation error or malformed input (never rules out the target).
    MalformedInvocation,
    /// Reachable surface gated behind authentication/higher privilege; transitions cell to
    /// `WaitCondition::AwaitingHigherPrivilege` and boosts upstream auth/pivot cells.
    #[serde(alias = "auth_blocked", alias = "unauthorized", alias = "forbidden")]
    AuthRequired,
    /// Target host/network currently unreachable; transitions cell to `WaitCondition::AwaitingReachability`.
    #[serde(alias = "host_unreachable", alias = "network_unreachable")]
    Unreachable,
}

impl ProbeDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TargetEvaluated => "target_evaluated",
            Self::RejectedByGateway => "rejected_by_gateway",
            Self::MalformedInvocation => "malformed_invocation",
            Self::AuthRequired => "auth_required",
            Self::Unreachable => "unreachable",
        }
    }
}

/// Deterministic 64-bit length-prefixed digest of a structured [`ScopeDescriptor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScopeDigest(pub u64);

/// Structured, delimiter-safe probe scope replacing fragile colon/comma-joined strings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeDescriptor {
    #[serde(default)]
    pub axes: BTreeMap<String, Value>,
}

impl ScopeDescriptor {
    pub fn from_axes(axes: BTreeMap<String, Value>) -> Self {
        Self { axes }
    }

    pub fn from_single(axis: impl Into<String>, value: Value) -> Self {
        let mut axes = BTreeMap::new();
        axes.insert(axis.into(), value);
        Self { axes }
    }

    /// Computes a collision-resistant length-prefixed FNV-1a 64-bit digest over sorted axes so
    /// values containing `:`, `,`, or newlines never collide.
    pub fn digest(&self) -> ScopeDigest {
        const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0100_0000_01b3;
        let mut hash = OFFSET;
        let mix = |h: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(PRIME);
            }
        };
        for (k, v) in &self.axes {
            let k_bytes = k.as_bytes();
            mix(&mut hash, &(k_bytes.len() as u64).to_le_bytes());
            mix(&mut hash, k_bytes);
            let v_canon = serde_json::to_string(v).unwrap_or_default();
            let v_bytes = v_canon.as_bytes();
            mix(&mut hash, &(v_bytes.len() as u64).to_le_bytes());
            mix(&mut hash, v_bytes);
        }
        ScopeDigest(hash)
    }

    /// Canonical, delimiter-safe key derived from [`Self::digest`].
    pub fn canonical_scope_key(&self) -> String {
        format!("scope_digest:{:016x}", self.digest().0)
    }
}

impl FrontierCellUpdate {
    pub fn new(
        surface_key: impl Into<String>,
        dimension: impl Into<String>,
        outcome: FrontierUpdateKind,
        evidence_event_id: impl Into<String>,
        author: AgentId,
    ) -> Self {
        Self {
            surface_key: surface_key.into(),
            dimension: dimension.into(),
            outcome,
            scope: None,
            scope_descriptor: None,
            disposition: ProbeDisposition::TargetEvaluated,
            evidence_event_id: evidence_event_id.into(),
            linked_new_facts: Vec::new(),
            differential_signal: false,
            discovered_new_surfaces: false,
            expandable: None,
            closure_proof: ClosureProofKind::BoundedSample,
            untested_gap: None,
            deviation: None,
            author,
        }
    }

    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = Some(scope.into());
        self
    }

    pub fn with_scope_descriptor(mut self, descriptor: ScopeDescriptor) -> Self {
        self.scope_descriptor = Some(descriptor);
        self
    }

    pub fn with_disposition(mut self, disposition: ProbeDisposition) -> Self {
        self.disposition = disposition;
        self
    }

    pub fn with_differential_signal(mut self, enabled: bool) -> Self {
        self.differential_signal = enabled;
        self
    }

    pub fn with_discovered_new_surfaces(mut self, enabled: bool) -> Self {
        self.discovered_new_surfaces = enabled;
        self
    }

    pub fn with_expandable(mut self, expandable: bool) -> Self {
        self.expandable = Some(expandable);
        self
    }

    pub fn with_closure_proof(mut self, proof: ClosureProofKind) -> Self {
        self.closure_proof = proof;
        self
    }

    pub fn with_untested_gap(mut self, gap: impl Into<String>) -> Self {
        let trimmed = gap.into().trim().to_owned();
        self.untested_gap = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    pub fn with_deviation(mut self, deviation: impl Into<String>) -> Self {
        let trimmed = deviation.into().trim().to_owned();
        self.deviation = (!trimmed.is_empty()).then_some(trimmed);
        self
    }
}

/// Fine-grained record of one already-tested input/parameter subset on a frontier cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriedScopeRecord {
    pub scope_key: String,
    pub evidence_event_id: String,
    pub recorded_at: DateTime<Utc>,
    #[serde(default)]
    pub differential_signal: bool,
    /// Optional untruncated description of what remains untested beyond `scope_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untested_gap: Option<String>,
    /// Optional contradiction reported between assigned handoff hypothesis and live observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deviation: Option<String>,
}

/// Current scheduling phase of `M14` `FrontierMatrix` / `FrontierDriver`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierWavePhase {
    #[default]
    BreadthFirst,
    DeepeningRecall,
    Exhausted,
}

impl FrontierWavePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BreadthFirst => "breadth_first",
            Self::DeepeningRecall => "deepening_recall",
            Self::Exhausted => "exhausted",
        }
    }
}

/// Result of checking whether a `scope_key` has already been executed on a cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeDuplicateCheck {
    pub is_duplicate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisory: Option<String>,
}

impl ScopeDuplicateCheck {
    pub fn fresh() -> Self {
        Self {
            is_duplicate: false,
            prior_evidence_event_id: None,
            advisory: None,
        }
    }
}

/// Computes `0.25^zero_gain_streak` (clamped exponent to prevent subnormal underflow).
pub fn exponential_backoff_multiplier(zero_gain_streak: u32) -> f64 {
    if zero_gain_streak == 0 {
        1.0
    } else {
        EXPONENTIAL_DECAY_BASE.powi(zero_gain_streak.min(16) as i32)
    }
}

/// Computes `0.5^retries` for `EnvError` cells so flaky or timed-out surfaces yield behind
/// fresh `Uncovered` cells instead of starving queue dispatch.
pub fn env_error_backoff_multiplier(retries: u32) -> f64 {
    if retries == 0 {
        1.0
    } else {
        ENV_ERROR_DECAY_BASE.powi(retries.min(16) as i32)
    }
}

fn has_strong_linked_evidence(cell: &FrontierCell, ctx: &FrontierScoringContext) -> bool {
    cell.linked_evidence_ids.iter().any(|ev_id| {
        ctx.lookup_evidence(ev_id).is_some_and(|rec| {
            rec.kind == EvidenceKind::InterestingPrimitive
                || rec.reopen_scope == ReopenScope::CrossSurface
        })
    })
}

fn has_substantive_breakthrough_provenance(cell: &FrontierCell) -> bool {
    !cell.linked_evidence_ids.is_empty()
        || matches!(
            cell.priority_tier,
            Some(PriorityTier::High | PriorityTier::Critical)
        )
        || matches!(cell.state, FrontierCellState::ReopenCandidate { .. })
        || cell
            .meta
            .as_ref()
            .and_then(|m| m.get("source"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("synthesizer"))
}

fn compute_structural_specificity(cell: &FrontierCell) -> f64 {
    if cell.effective_trust() == FrontierTrust::IsolatedNoise {
        return 0.0;
    }
    let mut q = 0.0_f64;
    let trimmed = cell.surface_key.trim();

    // 1. Parameterized query or intra-carrier sub-anchors (+0.035).
    if trimmed.contains('?') || !cell.sub_anchors.is_empty() {
        q += 0.035;
    }

    // 2. Explicit uppercase action verb or symbol/fragment boundary (+0.025).
    let (has_verb, body) = match trimmed.split_once(' ') {
        Some((head, rest))
            if !head.is_empty()
                && head.chars().all(|c| c.is_ascii_uppercase())
                && !rest.trim().is_empty() =>
        {
            (true, rest.trim())
        }
        _ => (false, trimmed),
    };
    if has_verb || trimmed.contains("::") || trimmed.contains('#') {
        q += 0.025;
    }

    // 3. Multi-segment path (>= 2 non-empty segments, +0.010).
    let no_query = body.split(['?', '#']).next().unwrap_or(body);
    let path_part = if let Some((_, after_scheme)) = no_query.split_once("://") {
        after_scheme.split_once('/').map(|(_, p)| p).unwrap_or("")
    } else {
        no_query
    };
    let seg_count = path_part.split('/').filter(|s| !s.is_empty()).count();
    if seg_count >= 2 {
        q += 0.010;
    }

    // 4. Granular ShortToken intent_tags (<= 0.015).
    q += ((cell.intent_tags.len().min(3)) as f64) * 0.005;

    // 5. Domain-agnostic AnalysisAspect micro-prior (0.000..=0.020), replacing alphabetical bias.
    let aspect = cell
        .canonical_dimension
        .unwrap_or_else(|| AnalysisAspect::from_raw(&cell.dimension).0);
    q += match aspect {
        AnalysisAspect::StateAndIdentity => 0.020,
        AnalysisAspect::DataflowAndInput => 0.016,
        AnalysisAspect::ComputationAndTransform => 0.012,
        AnalysisAspect::DependencyAndPivot => 0.008,
        AnalysisAspect::RuntimeAndTrace => 0.004,
        AnalysisAspect::StructureAndSurface => 0.000,
    };

    q.min(0.115)
}

fn is_boost_lease_valid(
    lease: &PriorityBoostLease,
    cell: &FrontierCell,
    cell_stem: &str,
    ctx: &FrontierScoringContext,
) -> bool {
    // 1. Version TTL check.
    if lease.ttl_versions > 0
        && ctx.current_version.saturating_sub(lease.granted_at_version) >= lease.ttl_versions
    {
        return false;
    }
    // 2. Consumer exclusion: never boost a surface whose stem is itself privilege-blocked.
    if lease.reason == BoostReason::UnblockPrivilege
        && ctx.privilege_blocked_surfaces.contains(cell_stem)
    {
        return false;
    }
    // 3. Real-time waiter validity: waiter cell (or host waiters when unscoped) must still be waiting.
    if let Some(waiter_key) = lease.granted_for_key.as_deref() {
        return ctx.active_waiting_cell_keys.contains(waiter_key);
    }
    let host_matches = |hosts: &HashSet<String>| -> bool {
        if hosts.is_empty() {
            return false;
        }
        match lease.target_host.as_deref().map(normalize_host_key) {
            Some(ref h) if !h.is_empty() => hosts.iter().any(|wh| {
                wh.is_empty() || wh.starts_with('/') || hosts_match(wh, h)
            }),
            _ => true,
        }
    };
    match lease.reason {
        BoostReason::UnblockPrivilege => host_matches(&ctx.active_waiting_privilege_hosts),
        BoostReason::UnblockReachability => host_matches(&ctx.active_waiting_reachability_hosts),
        BoostReason::OrthogonalAspectPivot => {
            let _ = cell;
            !ctx.active_waiting_cell_keys.is_empty()
        }
        BoostReason::DeepReplanPivot => {
            !cell.state.is_covered() && cell.zero_gain_streak == 0
        }
    }
}

fn has_active_deep_replan_pivot(cell: &FrontierCell, ctx: &FrontierScoringContext) -> bool {
    let trust = cell.effective_trust();
    if trust == FrontierTrust::IsolatedNoise || cell.priority_tier == Some(PriorityTier::Deferred) {
        return false;
    }
    if cell.state.is_covered() || cell.zero_gain_streak > 0 {
        return false;
    }
    let cell_stem = normalize_surface_identity(&cell.surface_key);
    cell.active_boosts.iter().any(|lease| {
        lease.reason == BoostReason::DeepReplanPivot
            && is_boost_lease_valid(lease, cell, &cell_stem, ctx)
    })
}

/// Computes the full auditable multi-factor [`PriorityBreakdown`] for `cell` under `ctx`:
/// `S = ClampTrust([B + M_causal + L_prereq + Q_struct] * D_attempt * D_prefix * D_stem)`.
pub fn compute_priority_breakdown_with_context(
    cell: &FrontierCell,
    ctx: &FrontierScoringContext,
) -> PriorityBreakdown {
    let trust = cell.effective_trust();
    let tier = dispatch_tier_with_context(cell, ctx);
    let deep_replan_pivot = has_active_deep_replan_pivot(cell, ctx);

    // 1. Intrinsic base B(c) gated by PriorityTier & FrontierTrust.
    let raw_base = if let Some(pt) = cell.priority_tier {
        pt.base_score()
    } else {
        let legacy_cap = if cell.linked_evidence_ids.is_empty() {
            1.05
        } else {
            1.40
        };
        cell.base_priority.clamp(0.05, legacy_cap)
    };
    let intrinsic_base = if deep_replan_pivot {
        raw_base.max(PriorityTier::Critical.base_score())
    } else {
        match trust {
            FrontierTrust::IsolatedNoise => raw_base.min(DECOY_FLOOR),
            FrontierTrust::Inferred => raw_base.clamp(0.05, INFERRED_PRIORITY),
            FrontierTrust::Confirmed => raw_base.clamp(0.05, 1.40),
        }
    };

    // 2. Causal evidence & breakthrough momentum M_causal <= 0.55.
    let mut w_ev = 0.0_f64;
    if trust != FrontierTrust::IsolatedNoise {
        for ev_id in &cell.linked_evidence_ids {
            if let Some(rec) = ctx.lookup_evidence(ev_id) {
                w_ev += match (rec.kind, rec.reopen_scope) {
                    (EvidenceKind::InterestingPrimitive, ReopenScope::CrossSurface) => 1.5,
                    (EvidenceKind::InterestingPrimitive, _) => 1.0,
                    (EvidenceKind::VerifiedFact | EvidenceKind::Deliverable, _) => 0.4,
                };
            }
        }
    }
    let evidence_bonus = if w_ev > 0.0 {
        0.30 * (1.0 - (-0.85 * w_ev).exp())
    } else {
        0.0
    };

    let v_spawn = cell.created_at_version.max(cell.reopened_at_version);
    let breakthrough_momentum = if ctx.breakthrough_version > 0
        && v_spawn >= ctx.breakthrough_version
        && trust == FrontierTrust::Confirmed
        && cell.priority_tier != Some(PriorityTier::Deferred)
    {
        let delta_v = ctx.current_version.saturating_sub(v_spawn) as f64;
        let raw = 0.20 * (-delta_v / 30.0).exp();
        if has_substantive_breakthrough_provenance(cell) {
            raw
        } else {
            raw.min(0.06)
        }
    } else {
        0.0
    };

    let is_reopen = matches!(cell.state, FrontierCellState::ReopenCandidate { .. })
        && trust != FrontierTrust::IsolatedNoise;
    let reopen_bonus = if is_reopen { REOPEN_PRIORITY_BONUS } else { 0.0 };
    let m_causal = (evidence_bonus + breakthrough_momentum + reopen_bonus).min(MAX_CAUSAL_BONUS);

    // 3. Revocable prerequisite boost leases L_prereq <= 0.25 (max aggregation + version decay).
    let cell_stem = normalize_surface_identity(&cell.surface_key);
    let mut prereq_lease_bonus = 0.0_f64;
    if trust != FrontierTrust::IsolatedNoise && cell.priority_tier != Some(PriorityTier::Deferred) {
        for lease in &cell.active_boosts {
            if !is_boost_lease_valid(lease, cell, &cell_stem, ctx) {
                continue;
            }
            let delta_v = ctx.current_version.saturating_sub(lease.granted_at_version) as f64;
            let decayed = lease.bonus.clamp(0.0, MAX_PREREQ_LEASE_BONUS) * (-delta_v / 20.0).exp();
            if decayed > prereq_lease_bonus {
                prereq_lease_bonus = decayed;
            }
        }
    }
    prereq_lease_bonus = prereq_lease_bonus.min(MAX_PREREQ_LEASE_BONUS);

    // 4. Pure structural specificity Q_struct in [0, 0.115].
    let structural_spec = compute_structural_specificity(cell);

    // 5. Multiplicative decay & saturation damping D_attempt * D_prefix * D_stem.
    let env_error_retries = match cell.state {
        FrontierCellState::EnvError { retries, .. } => retries,
        _ => 0,
    };
    let attempt_decay = if !is_reopen && (cell.zero_gain_streak > 0 || env_error_retries > 0) {
        exponential_backoff_multiplier(cell.zero_gain_streak)
            * env_error_backoff_multiplier(env_error_retries)
    } else {
        1.0
    };

    let prefix_damping = if is_fixed_action_leaf(&cell.surface_key) {
        1.0
    } else {
        matching_prefix_multiplier(&cell.path_prefix, &ctx.prefix_map)
    };

    let self_stem_counted = usize::from(
        cell.state.is_covered() || cell.zero_gain_streak > 0 || cell.wait_condition.is_waiting(),
    );
    let n_stem = ctx
        .stem_explored_counts
        .get(&cell_stem)
        .copied()
        .unwrap_or(0)
        .saturating_sub(self_stem_counted);
    let self_pref0 = usize::from(
        cell.zero_gain_streak > 0 && !cell.path_prefix.is_empty() && cell.path_prefix != "/",
    );
    let n_pref0 = if cell.path_prefix.is_empty() || cell.path_prefix == "/" {
        0
    } else {
        let host_k = extract_target_host(&cell.surface_key).unwrap_or_default();
        ctx.prefix_zero_gain_counts
            .get(&(host_k, cell.path_prefix.clone()))
            .copied()
            .unwrap_or(0)
            .saturating_sub(self_pref0)
    };
    let stem_saturation = (1.0 / (1.0 + 0.35 * (n_stem as f64)))
        * (1.0 / (1.0 + 0.12 * (n_pref0 as f64)));

    let raw_sum = intrinsic_base + m_causal + prereq_lease_bonus + structural_spec;
    let mut effective = raw_sum * attempt_decay * prefix_damping * stem_saturation;
    if !is_reopen
        && trust != FrontierTrust::IsolatedNoise
        && (cell.zero_gain_streak > 0 || env_error_retries > 0)
    {
        effective = effective.max(MIN_DECAYED_PRIORITY);
    }
    effective = if deep_replan_pivot {
        effective.clamp(MIN_DECAYED_PRIORITY, MAX_EFFECTIVE_PRIORITY)
    } else {
        match trust {
            FrontierTrust::IsolatedNoise => effective.clamp(0.0, DECOY_FLOOR),
            FrontierTrust::Inferred => effective.clamp(MIN_DECAYED_PRIORITY, INFERRED_PRIORITY),
            FrontierTrust::Confirmed => {
                effective.clamp(MIN_DECAYED_PRIORITY, MAX_EFFECTIVE_PRIORITY)
            }
        }
    };

    PriorityBreakdown {
        effective_priority: effective,
        dispatch_tier: tier.as_u8(),
        intrinsic_base,
        evidence_bonus,
        breakthrough_momentum,
        reopen_bonus,
        prereq_lease_bonus,
        structural_spec,
        attempt_decay,
        prefix_damping,
        stem_saturation,
        computed_at_version: ctx.current_version,
    }
}

/// Computes effective priority using full [`FrontierScoringContext`].
pub fn compute_effective_priority_with_context(
    cell: &FrontierCell,
    ctx: &FrontierScoringContext,
) -> f64 {
    compute_priority_breakdown_with_context(cell, ctx).effective_priority
}

/// Backward-compatible single-cell effective priority wrapper (uses an empty cross-cell context
/// populated only with `prefix_map`).
pub fn compute_effective_priority(
    cell: &FrontierCell,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> f64 {
    let mut ctx = FrontierScoringContext::with_prefix_map(prefix_map);
    ctx.current_version = cell
        .ledger_version
        .max(cell.created_at_version)
        .max(cell.reopened_at_version);
    compute_effective_priority_with_context(cell, &ctx)
}

/// Returns `true` when `scope` denotes a bounded/sampled subset rather than an exhaustive proof.
pub fn is_bounded_subset_scope(scope: &str) -> bool {
    let low = scope.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    const SUBSET_MARKERS: &[&str] = &[
        "..", "subset:", "sample:", "slice:", "batch:", "range:", "dict:", "list:", "top",
    ];
    SUBSET_MARKERS.iter().any(|m| low.contains(m))
}

/// Checks whether `scope_key` has already been tested on `cell`.
pub fn check_duplicate_scope(cell: &FrontierCell, scope_key: &str) -> ScopeDuplicateCheck {
    let norm = scope_key.trim();
    if norm.is_empty() {
        return ScopeDuplicateCheck::fresh();
    }

    if let Some(rec) = cell
        .tried_scopes
        .iter()
        .rev()
        .find(|r| r.scope_key.trim() == norm)
    {
        return ScopeDuplicateCheck {
            is_duplicate: true,
            prior_evidence_event_id: Some(rec.evidence_event_id.clone()),
            advisory: Some(format!(
                "Scope '{}' was already tested on ({}, {}) (prior evidence_event_id={}). Select an uncovered orthogonal surface or a distinct non-overlapping scope.",
                norm, cell.surface_key, cell.dimension, rec.evidence_event_id
            )),
        };
    }

    let fallback_hit = match &cell.state {
        FrontierCellState::ScopedTried {
            scopes,
            tried_scopes,
            last_event_id,
            ..
        } => {
            if let Some(rec) = tried_scopes.iter().rev().find(|r| r.scope_key.trim() == norm) {
                Some(rec.evidence_event_id.clone())
            } else if scopes.contains(norm) {
                Some(last_event_id.clone())
            } else {
                None
            }
        }
        FrontierCellState::ReopenCandidate { prior_scopes, .. } => {
            prior_scopes.contains(norm).then(|| "prior-scope".to_owned())
        }
        _ => None,
    };

    if let Some(ev_id) = fallback_hit {
        return ScopeDuplicateCheck {
            is_duplicate: true,
            prior_evidence_event_id: Some(ev_id.clone()),
            advisory: Some(format!(
                "Scope '{}' was already tested on ({}, {}) (prior evidence_event_id={}). Select an uncovered orthogonal surface or a distinct non-overlapping scope.",
                norm, cell.surface_key, cell.dimension, ev_id
            )),
        };
    }

    ScopeDuplicateCheck::fresh()
}

pub fn has_active_differential_signal(cell: &FrontierCell) -> bool {
    if cell.circuit_broken
        || cell.effective_trust() == FrontierTrust::IsolatedNoise
        || cell.zero_gain_streak > 0
    {
        return false;
    }
    matches!(
        cell.state,
        FrontierCellState::ScopedTried {
            expandable: true,
            ..
        }
    ) && cell
        .tried_scopes
        .last()
        .is_some_and(|rec| rec.differential_signal)
}

pub fn is_expandable_scoped_cell(cell: &FrontierCell) -> bool {
    !cell.circuit_broken
        && cell.effective_trust() != FrontierTrust::IsolatedNoise
        && matches!(
            cell.state,
            FrontierCellState::ScopedTried {
                expandable: true,
                ..
            }
        )
}

/// Returns `true` when the cell is tagged as carrying state-mutating side effects and must
/// therefore be dispatched serially (`K = 1`) rather than concurrently.
pub fn is_mutating_frontier_cell(cell: &FrontierCell) -> bool {
    if cell
        .meta
        .as_ref()
        .and_then(|m| m.get("mutating").or_else(|| m.get("side_effect")))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    let dim_l = cell.dimension.to_ascii_lowercase();
    dim_l.contains("write")
        || dim_l.contains("mutat")
        || dim_l.contains("delete")
        || dim_l.contains("state_change")
}

pub fn cell_tried_scope_keys(cell: &FrontierCell) -> Vec<String> {
    let mut keys = Vec::new();
    for rec in &cell.tried_scopes {
        let k = rec.scope_key.trim();
        if !k.is_empty() && !keys.iter().any(|existing: &String| existing == k) {
            keys.push(k.to_owned());
        }
    }
    match &cell.state {
        FrontierCellState::ScopedTried { scopes, .. } => {
            for s in scopes {
                let k = s.trim();
                if !k.is_empty() && !keys.iter().any(|existing| existing == k) {
                    keys.push(k.to_owned());
                }
            }
        }
        FrontierCellState::ReopenCandidate { prior_scopes, .. } => {
            for s in prior_scopes {
                let k = s.trim();
                if !k.is_empty() && !keys.iter().any(|existing| existing == k) {
                    keys.push(k.to_owned());
                }
            }
        }
        _ => {}
    }
    keys
}

/// Strict dispatch tiers (`0..=3`):
/// - `Tier 0` (`BreakthroughOrReopen`): `Confirmed` + (`ReopenCandidate`, `PriorityTier::Critical`,
///   or `Uncovered` created during/after `V_break` carrying strong linked evidence).
/// - `Tier 1` (`ConfirmedUncovered`): regular `Confirmed` `Uncovered` cells (excluding `Deferred`).
/// - `Tier 2` (`ActiveDifferentialOrDeferred`): `ScopedTried(differential_signal=true)`, `EnvError`,
///   `PriorityTier::Deferred`, or `Inferred`.
/// - `Tier 3` (`LowPriority`): `IsolatedNoise`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DispatchTier {
    BreakthroughOrReopen = 0,
    ConfirmedUncovered = 1,
    ActiveDifferentialOrDeferred = 2,
    LowPriority = 3,
}

impl DispatchTier {
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Backward-compatible alias for [`DispatchTier`].
pub type Phase1DispatchTier = DispatchTier;

/// Classifies a cell into its strict scheduling tier under `ctx`.
pub fn dispatch_tier_with_context(
    cell: &FrontierCell,
    ctx: &FrontierScoringContext,
) -> DispatchTier {
    let trust = cell.effective_trust();
    if trust == FrontierTrust::IsolatedNoise {
        return DispatchTier::LowPriority;
    }
    if has_active_deep_replan_pivot(cell, ctx) {
        return DispatchTier::BreakthroughOrReopen;
    }
    if trust == FrontierTrust::Inferred || cell.priority_tier == Some(PriorityTier::Deferred) {
        return DispatchTier::ActiveDifferentialOrDeferred;
    }
    match &cell.state {
        FrontierCellState::ReopenCandidate { .. } => DispatchTier::BreakthroughOrReopen,
        FrontierCellState::Uncovered => {
            if cell.priority_tier == Some(PriorityTier::Critical) {
                return DispatchTier::BreakthroughOrReopen;
            }
            let v_spawn = cell.created_at_version.max(cell.reopened_at_version);
            if ctx.breakthrough_version > 0
                && v_spawn >= ctx.breakthrough_version
                && has_strong_linked_evidence(cell, ctx)
            {
                return DispatchTier::BreakthroughOrReopen;
            }
            DispatchTier::ConfirmedUncovered
        }
        _ => DispatchTier::ActiveDifferentialOrDeferred,
    }
}

/// Context-free dispatch tier classifier (compatibility wrapper).
pub fn phase1_dispatch_tier(cell: &FrontierCell) -> DispatchTier {
    dispatch_tier_with_context(cell, &FrontierScoringContext::empty())
}

fn sort_ranked_cells_with_context(
    items: &mut [(f64, FrontierCell)],
    ctx: &FrontierScoringContext,
) {
    items.sort_by(|(sa, ca), (sb, cb)| {
        let ta = ca
            .last_priority_breakdown
            .as_ref()
            .map(|b| b.dispatch_tier)
            .unwrap_or_else(|| dispatch_tier_with_context(ca, ctx).as_u8());
        let tb = cb
            .last_priority_breakdown
            .as_ref()
            .map(|b| b.dispatch_tier)
            .unwrap_or_else(|| dispatch_tier_with_context(cb, ctx).as_u8());
        ta.cmp(&tb)
            .then_with(|| sb.total_cmp(sa))
            .then_with(|| fnv1a_64(&ca.cell_key).cmp(&fnv1a_64(&cb.cell_key)))
    });
}

/// Two-phase deterministic queue ranking under full [`FrontierScoringContext`], attaching each
/// cell's computed [`PriorityBreakdown`] in memory and sorting via
/// `(DispatchTier ASC, effective_priority DESC, fnv1a_64(cell_key) ASC)`.
pub fn rank_frontier_queue_with_context(
    cells: Vec<FrontierCell>,
    ctx: &FrontierScoringContext,
    freeze_inferred: bool,
) -> (FrontierWavePhase, Vec<(f64, FrontierCell)>) {
    let mut phase1_non_decoy = Vec::new();
    let mut phase2_expandable = Vec::new();
    let mut decoy_dispatchable = Vec::new();

    for mut cell in cells {
        if cell.circuit_broken || cell.wait_condition.is_waiting() {
            continue;
        }
        let trust = cell.effective_trust();
        if trust == FrontierTrust::IsolatedNoise {
            if !freeze_inferred && cell.state.is_dispatchable() {
                let bd = compute_priority_breakdown_with_context(&cell, ctx);
                let score = bd.effective_priority;
                cell.last_priority_breakdown = Some(bd);
                decoy_dispatchable.push((score, cell));
            }
            continue;
        }
        if freeze_inferred && trust == FrontierTrust::Inferred {
            continue;
        }
        if cell.state.is_dispatchable() || has_active_differential_signal(&cell) {
            let bd = compute_priority_breakdown_with_context(&cell, ctx);
            let score = bd.effective_priority;
            cell.last_priority_breakdown = Some(bd);
            phase1_non_decoy.push((score, cell));
        } else if is_expandable_scoped_cell(&cell) {
            let bd = compute_priority_breakdown_with_context(&cell, ctx);
            let score = bd.effective_priority;
            cell.last_priority_breakdown = Some(bd);
            phase2_expandable.push((score, cell));
        }
    }

    if !phase1_non_decoy.is_empty() {
        sort_ranked_cells_with_context(&mut phase1_non_decoy, ctx);
        return (FrontierWavePhase::BreadthFirst, phase1_non_decoy);
    }
    if !phase2_expandable.is_empty() {
        sort_ranked_cells_with_context(&mut phase2_expandable, ctx);
        return (FrontierWavePhase::DeepeningRecall, phase2_expandable);
    }
    if !decoy_dispatchable.is_empty() {
        sort_ranked_cells_with_context(&mut decoy_dispatchable, ctx);
        return (FrontierWavePhase::BreadthFirst, decoy_dispatchable);
    }
    (FrontierWavePhase::Exhausted, Vec::new())
}

/// Two-phase deterministic queue ranking with optional budget annealing (`freeze_inferred`).
pub fn rank_frontier_queue_with_options(
    cells: Vec<FrontierCell>,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
    freeze_inferred: bool,
) -> (FrontierWavePhase, Vec<(f64, FrontierCell)>) {
    let ctx = FrontierScoringContext::build(&cells, &[], &[], prefix_map, 0);
    rank_frontier_queue_with_context(cells, &ctx, freeze_inferred)
}

pub fn rank_frontier_queue(
    cells: Vec<FrontierCell>,
    prefix_map: &BTreeMap<String, PrefixDampingRecord>,
) -> (FrontierWavePhase, Vec<(f64, FrontierCell)>) {
    rank_frontier_queue_with_options(cells, prefix_map, false)
}

pub(super) async fn is_transport_failure_event(
    event_log: &dyn EventLog,
    evidence_event_id: &str,
) -> bool {
    let trimmed = evidence_event_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(snap) = verify_evidence_event(event_log, trimmed).await
        && snap.timed_out
    {
        return true;
    }
    let Ok(Some(ev)) = event_log.get(&EventId::from_string(trimmed)).await else {
        return false;
    };
    if let EventPayload::ToolResult { output, .. } = &ev.payload {
        if output
            .metadata
            .get("timed_out")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return true;
        }
        let exit_code = output.metadata.get("exit_code").and_then(Value::as_i64);
        let tool_failed = output.is_error || exit_code.is_some_and(|c| c != 0);
        if !tool_failed {
            return false;
        }
        let lower = output.content.to_ascii_lowercase();
        const TRANSPORT_SIGNALS: &[&str] = &[
            "timed out",
            "timeout",
            "connection reset",
            "econnreset",
            "econnrefused",
            "connection refused",
            "broken pipe",
            "unexpected eof",
            "502 bad gateway",
            "503 service unavailable",
            "504 gateway timeout",
        ];
        if TRANSPORT_SIGNALS.iter().any(|sig| lower.contains(sig)) {
            return true;
        }
    }
    false
}

/// False-negative guardrail: detects shallow gateway/format/CLI syntax failures (e.g. `400/422`,
/// missing required header, invalid JSON/CLI usage) that MUST NOT seal a cell as `HardClosed`.
pub async fn is_shallow_syntax_or_gateway_error(
    event_log: &dyn EventLog,
    evidence_event_id: &str,
) -> bool {
    let trimmed = evidence_event_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(Some(ev)) = event_log.get(&EventId::from_string(trimmed)).await else {
        return false;
    };
    if let EventPayload::ToolResult { output, .. } = &ev.payload {
        let exit_code = output
            .metadata
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        if matches!(exit_code, Some(2 | 126 | 127)) {
            return true;
        }
        let lower = output.content.to_ascii_lowercase();
        const SHALLOW_ERROR_SIGNALS: &[&str] = &[
            "400 bad request",
            "http/1.1 400",
            "http/2 400",
            "status: 400",
            "422 unprocessable",
            "http/1.1 422",
            "http/2 422",
            "status: 422",
            "415 unsupported media",
            "invalid json",
            "json decode error",
            "malformed json",
            "syntax error",
            "missing required header",
            "unrecognized option",
            "invalid option",
            "command not found",
            "usage:",
        ];
        if SHALLOW_ERROR_SIGNALS.iter().any(|sig| lower.contains(sig)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontier_trust_deserializes_lenient_variants() {
        assert_eq!(
            serde_json::from_str::<FrontierTrust>("\"likely\"").unwrap(),
            FrontierTrust::Inferred
        );
        assert_eq!(
            serde_json::from_str::<FrontierTrust>("\"confirmed\"").unwrap(),
            FrontierTrust::Confirmed
        );
        assert_eq!(
            serde_json::from_str::<FrontierTrust>("\"decoy\"").unwrap(),
            FrontierTrust::IsolatedNoise
        );
    }

    #[test]
    fn surface_identity_collapses_method_aliases_and_preserves_authority() {
        assert_eq!(normalize_surface_identity("DIR /a/"), "/a");
        assert_eq!(normalize_surface_identity("GET /a/"), "/a");
        assert_eq!(
            normalize_surface_identity("GET http://198.51.100.1:80/a/?x=1"),
            "198.51.100.1/a"
        );
        assert_eq!(
            normalize_surface_identity("POST http://198.51.100.1:80/a/"),
            "198.51.100.1/a"
        );
        assert_eq!(
            normalize_surface_identity("https://198.51.100.1:443/a/"),
            "198.51.100.1/a"
        );
        assert_eq!(
            normalize_surface_identity("http://198.51.100.1:8080/a/"),
            "198.51.100.1:8080/a"
        );
        assert_ne!(
            normalize_surface_identity("http://198.51.100.1:80/a/"),
            normalize_surface_identity("http://203.0.113.4:80/a/")
        );
        assert_eq!(normalize_surface_identity("module::symbol"), "module::symbol");
    }

    #[test]
    fn canonicalize_surface_key_strips_query_values_without_magic_strings() {
        assert_eq!(
            canonicalize_surface_key("GET /item?a=val1&b=val2"),
            "GET /item?a&b"
        );
        assert_eq!(
            canonicalize_surface_key("GET /item?b=other2&a=other1"),
            "GET /item?a&b"
        );
        assert_eq!(
            canonicalize_surface_key("GET http://203.0.113.4:80/view?tab=users&id=99"),
            "GET http://203.0.113.4/view?id&tab"
        );
        assert_eq!(
            canonicalize_surface_key("GET https://203.0.113.4:443/view?id=1"),
            "GET https://203.0.113.4/view?id"
        );
        assert_eq!(
            canonicalize_surface_key("tcp://203.0.113.2:2222"),
            "tcp://203.0.113.2:2222"
        );
        assert_eq!(
            canonicalize_surface_key("src/auth.rs::verify_token"),
            "src/auth.rs::verify_token"
        );
    }

    #[test]
    fn scope_descriptor_digest_prevents_delimiter_collisions() {
        let mut a = BTreeMap::new();
        a.insert("dict".to_owned(), serde_json::json!("a:b,c\nd"));
        a.insert("user".to_owned(), serde_json::json!("x"));
        let mut b = BTreeMap::new();
        b.insert("dict".to_owned(), serde_json::json!("a"));
        b.insert("user".to_owned(), serde_json::json!("b,c\nd:x"));
        let da = ScopeDescriptor::from_axes(a);
        let db = ScopeDescriptor::from_axes(b);
        assert_ne!(da.digest(), db.digest());
        assert_ne!(da.canonical_scope_key(), db.canonical_scope_key());
        assert_eq!(da.digest(), da.clone().digest());
    }

    #[test]
    fn env_error_retries_decay_below_fresh_uncovered_cells() {
        let now = Utc::now();
        let make_cell = |surface: &str, prio: f64, state: FrontierCellState| FrontierCell {
            cell_key: format!("k:{surface}"),
            surface_key: surface.to_owned(),
            dimension: "input".to_owned(),
            path_prefix: "/".to_owned(),
            state,
            base_priority: prio,
            is_decoy_candidate: false,
            trust: FrontierTrust::Confirmed,
            consecutive_scoped_strikes: 0,
            zero_gain_streak: 0,
            circuit_broken: false,
            circuit_break_reason: None,
            last_fact_version: None,
            evidence_event_id: None,
            meta: None,
            tried_scopes: Vec::new(),
            reopen_reason: None,
            canonical_dimension: None,
            intent_tags: std::collections::BTreeSet::new(),
            sub_anchors: std::collections::BTreeSet::new(),
            linked_evidence_ids: std::collections::BTreeSet::new(),
            wait_condition: crate::m14_frontier_ledger::dimensions::WaitCondition::None,
            priority_tier: None,
            active_boosts: Vec::new(),
            created_at_version: 0,
            reopened_at_version: 0,
            reopen_count: 0,
            closure_proof: Default::default(),
            closure_origin: Default::default(),
            closed_at_version: 0,
            last_priority_breakdown: None,
            ledger_version: 0,
            updated_at: now,
        };
        let flaky = make_cell(
            "GET /slow",
            1.25,
            FrontierCellState::EnvError {
                retries: 1,
                last_event_id: Some("ev-1".to_owned()),
            },
        );
        let fresh = make_cell("GET /fresh", 1.0, FrontierCellState::Uncovered);
        let prefix_map = BTreeMap::new();
        let p_flaky = compute_effective_priority(&flaky, &prefix_map);
        let p_fresh = compute_effective_priority(&fresh, &prefix_map);
        assert!(
            p_flaky > 0.45 && p_flaky < 0.65,
            "expected decayed flaky score around (1.05 + Q_struct) * 0.5, got {p_flaky}"
        );
        assert!(p_fresh > p_flaky);
        let (phase, ranked) = rank_frontier_queue(vec![flaky, fresh], &prefix_map);
        assert_eq!(phase, FrontierWavePhase::BreadthFirst);
        assert_eq!(ranked[0].1.surface_key, "GET /fresh");
        assert_eq!(ranked[1].1.surface_key, "GET /slow");
    }

    #[test]
    fn phase1_tier_orders_confirmed_reopen_then_uncovered_ahead_of_scoped_tried() {
        let now = Utc::now();
        let make = |surface: &str, trust: FrontierTrust, state: FrontierCellState| FrontierCell {
            cell_key: format!("k:{surface}"),
            surface_key: surface.to_owned(),
            dimension: "computation_and_transform".to_owned(),
            path_prefix: "/".to_owned(),
            state,
            base_priority: 1.0,
            is_decoy_candidate: false,
            trust,
            consecutive_scoped_strikes: 0,
            zero_gain_streak: 0,
            circuit_broken: false,
            circuit_break_reason: None,
            last_fact_version: None,
            evidence_event_id: None,
            meta: None,
            tried_scopes: Vec::new(),
            reopen_reason: None,
            canonical_dimension: None,
            intent_tags: std::collections::BTreeSet::new(),
            sub_anchors: std::collections::BTreeSet::new(),
            linked_evidence_ids: std::collections::BTreeSet::new(),
            wait_condition: crate::m14_frontier_ledger::dimensions::WaitCondition::None,
            priority_tier: None,
            active_boosts: Vec::new(),
            created_at_version: 0,
            reopened_at_version: 0,
            reopen_count: 0,
            closure_proof: Default::default(),
            closure_origin: Default::default(),
            closed_at_version: 0,
            last_priority_breakdown: None,
            ledger_version: 0,
            updated_at: now,
        };
        let mut probed_alpha = make(
            "GET /alpha",
            FrontierTrust::Confirmed,
            FrontierCellState::ScopedTried {
                scopes: std::collections::BTreeSet::from(["s1".to_owned()]),
                tried_scopes: Vec::new(),
                expandable: true,
                attempts: 1,
                last_event_id: "ev-1".to_owned(),
            },
        );
        probed_alpha.tried_scopes.push(TriedScopeRecord {
            scope_key: "s1".to_owned(),
            evidence_event_id: "ev-1".to_owned(),
            recorded_at: now,
            differential_signal: true,
            untested_gap: None,
            deviation: None,
        });
        let fresh_z = make("z_carrier.bin", FrontierTrust::Confirmed, FrontierCellState::Uncovered);
        let inferred_a = make("a_inferred", FrontierTrust::Inferred, FrontierCellState::Uncovered);
        let reopen_m = make(
            "m_reopened",
            FrontierTrust::Confirmed,
            FrontierCellState::ReopenCandidate {
                reason: "evidence:key".to_owned(),
                prior_scopes: std::collections::BTreeSet::from(["s0".to_owned()]),
            },
        );

        let prefix_map = BTreeMap::new();
        let (phase, ranked) = rank_frontier_queue(
            vec![probed_alpha, inferred_a, fresh_z, reopen_m],
            &prefix_map,
        );
        assert_eq!(phase, FrontierWavePhase::BreadthFirst);
        let order: Vec<&str> = ranked.iter().map(|(_, c)| c.surface_key.as_str()).collect();
        assert_eq!(
            order,
            vec!["m_reopened", "z_carrier.bin", "GET /alpha", "a_inferred"],
            "Confirmed Reopen > Confirmed Uncovered > Confirmed ScopedTried(diff=true) > Inferred"
        );
    }
}
