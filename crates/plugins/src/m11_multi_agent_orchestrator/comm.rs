//! Bidirectional subagent communication hub (`SubagentCommHub`) for `M11`.
//!
//! Supports two independently configurable capabilities (both enabled by default):
//! 1. **Subagent -> Leader proactive messaging** (`subagent_to_leader_messaging`):
//!    - Native subagents call `message_leader`;
//!    - ACP subagents emit `[[TO_LEADER]]` / `[[TO_LEADER:<kind>]]` lines in streaming output
//!      (parsed by [`AcpSubagentSessionBridge`] with zero MCP dependency).
//! 2. **Leader -> Subagent mid-flight steering** (`leader_to_subagent_steering`):
//!    - Native subagents receive live `SteeringMessage`s directly in their `SessionState`;
//!    - ACP subagents use hard steering (`CancelNotification` + follow-up `session/prompt` on
//!      the same persistent ACP session, zero MCP).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, CoreError, CoreResult, EventEnvelope, EventPayload, ExecutorKind, SessionState,
    SteeringMessage,
};
use qioqio_tools::SubagentOutcome;
use qioqio_tools::subagent::ModelTier;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc, watch};

pub use super::comm_acp::{
    ACP_TO_LEADER_MARKER, AcpSubagentSessionBridge, parse_acp_to_leader_line,
};

/// Bounded capacity of the monotonic lifecycle event ring maintained by [`SubagentCommHub`].
pub const SUBAGENT_EVENT_RING_CAPACITY: usize = 256;
/// Hard cap on active `Running` branches per `branch_group_id`.
pub const MAX_ACTIVE_BRANCHES_PER_GROUP: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
    Aborted,
}

impl SubagentStatus {
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Lifecycle event categories tracked in [`SubagentCommHub`]'s bounded 256-entry ring buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentLifecycleEventKind {
    Spawned,
    StatusChanged,
    ToolCall,
    MessageToLeader,
    Steered,
    Completed,
    Failed,
    Aborted,
}

/// One bounded lifecycle observation recorded with a strictly monotonic `seq`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentLifecycleEvent {
    pub seq: u64,
    pub subagent_id: String,
    pub role: String,
    pub kind: SubagentLifecycleEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<SubagentStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub timestamp: DateTime<Utc>,
}

/// Result of [`SubagentCommHub::events_since`], signaling eviction or hub restart via `reset`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentEventSlice {
    pub events: Vec<SubagentLifecycleEvent>,
    pub latest_seq: u64,
    pub reset: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentMessageKind {
    #[default]
    Progress,
    Question,
    Finding,
    Alert,
    Converged,
    DeadEnd,
}

impl SubagentMessageKind {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "question" | "ask" => Self::Question,
            "finding" | "result" => Self::Finding,
            "alert" | "warning" | "error" | "blocker" => Self::Alert,
            "converged" | "solved" | "breakthrough" => Self::Converged,
            "dead_end" | "inconclusive" | "no_finding" => Self::DeadEnd,
            _ => Self::Progress,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Progress => "progress",
            Self::Question => "question",
            Self::Finding => "finding",
            Self::Alert => "alert",
            Self::Converged => "converged",
            Self::DeadEnd => "dead_end",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentMessage {
    pub id: String,
    pub from_subagent_id: String,
    pub role: String,
    pub kind: SubagentMessageKind,
    pub content: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSnapshot {
    pub subagent_id: String,
    pub role: String,
    pub executor: String,
    pub status: SubagentStatus,
    pub task_preview: String,
    pub steering_count: usize,
    pub message_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<SubagentOutcome>,
    /// Wall-clock seconds elapsed since registration (frozen upon terminal completion).
    #[serde(default)]
    pub elapsed_secs: u64,
    /// Total tool invocations observed for this subagent.
    #[serde(default)]
    pub tool_calls: u64,
    /// Most recently observed tool name executed by this subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool: Option<String>,
    /// Seconds elapsed since the most recent lifecycle, tool, steering, or message event.
    #[serde(default)]
    pub last_event_age_secs: u64,
    /// Monotonic lifecycle sequence number recorded when this subagent reached a terminal state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model_tier: Option<ModelTier>,
    #[serde(default)]
    pub frontier_slot_busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_group_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerDeliveryResult {
    pub subagent_id: String,
    pub role: String,
    pub mode: String,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if requires &T
fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitSubagentResult {
    pub completed: bool,
    pub timed_out: bool,
    pub subagents: Vec<SubagentSnapshot>,
    pub messages: Vec<SubagentMessage>,
    /// `true` when at least one matching subagent is in a terminal state (e.g. `wait_any` wake-up).
    #[serde(default)]
    pub any_completed: bool,
    /// Incremental lifecycle events strictly after `after_seq` (populated when `after_seq` is requested).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<SubagentLifecycleEvent>,
    /// Latest monotonic lifecycle sequence on the hub at return time.
    #[serde(default)]
    pub latest_seq: u64,
    /// `true` when the requested `after_seq` was evicted from the bounded ring or post-dates a restart.
    #[serde(default)]
    pub events_reset: bool,
    /// Count of previously settled historical subagents omitted from compacted incremental tool output.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub omitted_historical_subagents: usize,
}

pub enum LiveSubagentTransport {
    /// Pre-registered background entry before the spawned task attaches its concrete transport.
    Pending {
        pending_steers: Vec<(String, String)>,
        cancel_requested: bool,
    },
    Native {
        sub_session: Arc<dyn SessionState>,
        cancel_tx: watch::Sender<bool>,
    },
    AcpHardSteer {
        steer_tx: mpsc::UnboundedSender<String>,
        cancel_tx: watch::Sender<bool>,
    },
    RoomMember {
        steer_tx: mpsc::UnboundedSender<String>,
        cancel_tx: watch::Sender<bool>,
    },
    Closed,
}

struct SubagentEntry {
    subagent_id: String,
    role: String,
    executor: String,
    task_preview: String,
    status: SubagentStatus,
    steering_count: usize,
    message_count: usize,
    transport: LiveSubagentTransport,
    outcome: Option<SubagentOutcome>,
    finished_notify: Arc<Notify>,
    created_seq: u64,
    started_at: Instant,
    finished_at: Option<Instant>,
    last_event_at: Instant,
    tool_calls: u64,
    last_tool: Option<String>,
    completed_seq: Option<u64>,
    effective_model_tier: Option<ModelTier>,
    frontier_slot_busy: bool,
    branch_group_id: Option<String>,
    cancel_siblings_on_success: bool,
    branch_opt_out_converge: bool,
    converge_cancelled: bool,
    converge_abort_seq: Option<u64>,
}

impl SubagentEntry {
    fn snapshot_at(&self, now: Instant) -> SubagentSnapshot {
        let elapsed_secs = self
            .finished_at
            .unwrap_or(now)
            .saturating_duration_since(self.started_at)
            .as_secs();
        let last_event_age_secs = now.saturating_duration_since(self.last_event_at).as_secs();
        SubagentSnapshot {
            subagent_id: self.subagent_id.clone(),
            role: self.role.clone(),
            executor: self.executor.clone(),
            status: self.status,
            task_preview: self.task_preview.clone(),
            steering_count: self.steering_count,
            message_count: self.message_count,
            outcome: self.outcome.clone(),
            elapsed_secs,
            tool_calls: self.tool_calls,
            last_tool: self.last_tool.clone(),
            last_event_age_secs,
            completed_seq: self.completed_seq,
            effective_model_tier: self.effective_model_tier,
            frontier_slot_busy: self.frontier_slot_busy,
            branch_group_id: self.branch_group_id.clone(),
        }
    }

    fn snapshot(&self) -> SubagentSnapshot {
        self.snapshot_at(Instant::now())
    }
}

struct LifecycleEventRing {
    capacity: usize,
    latest_seq: u64,
    events: VecDeque<SubagentLifecycleEvent>,
}

impl LifecycleEventRing {
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            latest_seq: 0,
            events: VecDeque::with_capacity(cap),
        }
    }

    fn push(
        &mut self,
        subagent_id: impl Into<String>,
        role: impl Into<String>,
        kind: SubagentLifecycleEventKind,
        status: Option<SubagentStatus>,
        tool_name: Option<String>,
        detail: Option<String>,
    ) -> u64 {
        self.latest_seq = self.latest_seq.saturating_add(1);
        let seq = self.latest_seq;
        if self.events.len() >= self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(SubagentLifecycleEvent {
            seq,
            subagent_id: subagent_id.into(),
            role: role.into(),
            kind,
            status,
            tool_name,
            detail,
            timestamp: Utc::now(),
        });
        seq
    }

    fn events_since(&self, after_seq: u64) -> SubagentEventSlice {
        let earliest_seq = self.events.front().map(|e| e.seq);
        let reset = after_seq > self.latest_seq
            || earliest_seq.is_some_and(|first| after_seq.saturating_add(1) < first);
        let events = if after_seq > self.latest_seq {
            self.events.iter().cloned().collect()
        } else {
            self.events
                .iter()
                .filter(|e| e.seq > after_seq)
                .cloned()
                .collect()
        };
        SubagentEventSlice {
            events,
            latest_seq: self.latest_seq,
            reset,
        }
    }
}

struct LeaderInboxItem {
    message: SubagentMessage,
    pushed_to_parent_session: bool,
    delivered_to_wait: bool,
}

#[derive(Default)]
struct BranchGroupState {
    members: Vec<String>,
    converged: bool,
    winner_subagent_id: Option<String>,
}

/// Shared communication hub owned by `MultiAgentOrchestratorPlugin`.
pub struct SubagentCommHub {
    subagent_to_leader_enabled: AtomicBool,
    leader_to_subagent_enabled: AtomicBool,
    seq: AtomicU64,
    msg_seq: AtomicU64,
    parent_session: StdRwLock<Option<Arc<dyn SessionState>>>,
    entries: StdMutex<BTreeMap<String, SubagentEntry>>,
    branch_groups: StdMutex<BTreeMap<String, BranchGroupState>>,
    inbox: StdMutex<VecDeque<LeaderInboxItem>>,
    event_ring: StdMutex<LifecycleEventRing>,
    delivered_terminal_summaries: StdMutex<HashSet<(String, u64)>>,
    max_active_running: Option<usize>,
    max_wait_timeout_secs: Option<u64>,
    parent_steer_signal: Option<(Arc<Notify>, Arc<AtomicUsize>)>,
    any_change_notify: Arc<Notify>,
    any_completion_notify: Arc<Notify>,
    inbox_notify: Arc<Notify>,
}

impl SubagentCommHub {
    pub fn new(
        subagent_to_leader_enabled: bool,
        leader_to_subagent_enabled: bool,
        parent_session: Option<Arc<dyn SessionState>>,
    ) -> Self {
        Self {
            subagent_to_leader_enabled: AtomicBool::new(subagent_to_leader_enabled),
            leader_to_subagent_enabled: AtomicBool::new(leader_to_subagent_enabled),
            seq: AtomicU64::new(0),
            msg_seq: AtomicU64::new(0),
            parent_session: StdRwLock::new(parent_session),
            entries: StdMutex::new(BTreeMap::new()),
            branch_groups: StdMutex::new(BTreeMap::new()),
            inbox: StdMutex::new(VecDeque::new()),
            event_ring: StdMutex::new(LifecycleEventRing::new(SUBAGENT_EVENT_RING_CAPACITY)),
            delivered_terminal_summaries: StdMutex::new(HashSet::new()),
            max_active_running: None,
            max_wait_timeout_secs: None,
            parent_steer_signal: None,
            any_change_notify: Arc::new(Notify::new()),
            any_completion_notify: Arc::new(Notify::new()),
            inbox_notify: Arc::new(Notify::new()),
        }
    }

    pub fn with_max_active_running(mut self, max_running: usize) -> Self {
        self.max_active_running = Some(max_running.max(1));
        self
    }

    pub fn with_max_wait_timeout_secs(mut self, max_secs: u64) -> Self {
        self.max_wait_timeout_secs = Some(max_secs.max(1));
        self
    }

    pub fn with_parent_steer_signal(
        mut self,
        notify: Arc<Notify>,
        pending_steers: Arc<AtomicUsize>,
    ) -> Self {
        self.parent_steer_signal = Some((notify, pending_steers));
        self
    }

    pub fn max_wait_timeout_secs(&self) -> Option<u64> {
        self.max_wait_timeout_secs
    }

    pub fn parent_steer_signal(&self) -> Option<(Arc<Notify>, Arc<AtomicUsize>)> {
        self.parent_steer_signal
            .as_ref()
            .map(|(n, p)| (Arc::clone(n), Arc::clone(p)))
    }

    /// Queries lifecycle events strictly newer than `after_seq` from the bounded 256-entry ring.
    /// Sets `reset = true` whenever `after_seq` is older than the earliest retained sequence
    /// (eviction) or greater than `latest_seq` (hub restart).
    pub fn events_since(&self, after_seq: u64) -> SubagentEventSlice {
        let Ok(ring) = self.event_ring.lock() else {
            return SubagentEventSlice {
                events: Vec::new(),
                latest_seq: 0,
                reset: after_seq > 0,
            };
        };
        ring.events_since(after_seq)
    }

    /// Returns the latest monotonic sequence number recorded in the lifecycle event ring.
    pub fn latest_event_seq(&self) -> u64 {
        self.event_ring
            .lock()
            .map(|ring| ring.latest_seq)
            .unwrap_or(0)
    }

    /// Marks `(subagent_id, completed_seq)` as having had its full terminal summary delivered
    /// to the leader via `wait_subagent`. Returns `true` on the FIRST delivery (caller MUST emit
    /// the full `outcome.summary`), and `false` on subsequent repeat deliveries for the exact
    /// same terminal completion (caller may collapse the summary when `after_seq` was omitted).
    pub(crate) fn mark_terminal_summary_delivered(
        &self,
        subagent_id: &str,
        completed_seq: u64,
    ) -> bool {
        let Ok(mut set) = self.delivered_terminal_summaries.lock() else {
            return true;
        };
        if set.len() > 2048 {
            set.clear();
        }
        set.insert((subagent_id.to_owned(), completed_seq))
    }

    fn record_lifecycle_event(
        &self,
        subagent_id: &str,
        role: &str,
        kind: SubagentLifecycleEventKind,
        status: Option<SubagentStatus>,
        tool_name: Option<String>,
        detail: Option<String>,
    ) -> u64 {
        let Ok(mut ring) = self.event_ring.lock() else {
            return 0;
        };
        ring.push(subagent_id, role, kind, status, tool_name, detail)
    }

    /// Lightweight health-telemetry hook recording a tool invocation observed on `subagent_id`.
    pub fn record_tool_activity(
        &self,
        subagent_id: &str,
        tool_name: &str,
        detail: Option<&str>,
    ) {
        let trimmed_tool = tool_name.trim();
        if trimmed_tool.is_empty() {
            return;
        }
        let now = Instant::now();
        let clean_detail = detail
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(160).collect::<String>());
        let role = if let Ok(mut map) = self.entries.lock() {
            if let Some(entry) = map.get_mut(subagent_id) {
                entry.tool_calls = entry.tool_calls.saturating_add(1);
                entry.last_tool = Some(trimmed_tool.to_owned());
                entry.last_event_at = now;
                let status = entry.status;
                let role = entry.role.clone();
                self.record_lifecycle_event(
                    subagent_id,
                    &role,
                    SubagentLifecycleEventKind::ToolCall,
                    Some(status),
                    Some(trimmed_tool.to_owned()),
                    clean_detail,
                );
                return;
            }
            "unknown".to_owned()
        } else {
            "unknown".to_owned()
        };
        self.record_lifecycle_event(
            subagent_id,
            &role,
            SubagentLifecycleEventKind::ToolCall,
            None,
            Some(trimmed_tool.to_owned()),
            clean_detail,
        );
    }

    pub fn set_parent_session(&self, session: Option<Arc<dyn SessionState>>) {
        if let Ok(mut guard) = self.parent_session.write() {
            *guard = session;
        }
    }

    pub fn is_subagent_to_leader_enabled(&self) -> bool {
        self.subagent_to_leader_enabled.load(Ordering::Relaxed)
    }

    pub fn set_subagent_to_leader_enabled(&self, enabled: bool) {
        self.subagent_to_leader_enabled
            .store(enabled, Ordering::Relaxed);
    }

    pub fn is_leader_to_subagent_enabled(&self) -> bool {
        self.leader_to_subagent_enabled.load(Ordering::Relaxed)
    }

    pub fn set_leader_to_subagent_enabled(&self, enabled: bool) {
        self.leader_to_subagent_enabled
            .store(enabled, Ordering::Relaxed);
    }

    pub fn allocate_id(&self, role: &str) -> String {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let sanitized: String = role
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let clean = sanitized.trim_matches('-');
        let slug = if clean.is_empty() { "worker" } else { clean };
        format!("sub-{slug}-{seq}")
    }

    pub fn pre_register_pending(
        &self,
        subagent_id: String,
        role: String,
        executor: String,
        task_preview: String,
    ) {
        let _ = self.pre_register_branch_pending(
            subagent_id,
            role,
            executor,
            task_preview,
            None,
            false,
            MAX_ACTIVE_BRANCHES_PER_GROUP,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pre_register_branch_pending(
        &self,
        subagent_id: String,
        role: String,
        executor: String,
        task_preview: String,
        branch_group_id: Option<String>,
        cancel_siblings_on_success: bool,
        max_active_branches: usize,
    ) -> CoreResult<()> {
        let created_seq = self.seq.load(Ordering::Relaxed);
        let now = Instant::now();
        let mut map = self
            .entries
            .lock()
            .map_err(|_| CoreError::InvalidState("subagent comm hub lock poisoned".to_owned()))?;
        if let Some(existing) = map.get(&subagent_id)
            && existing.status == SubagentStatus::Running
        {
            return Err(CoreError::Conflict(format!(
                "subagent '{subagent_id}' is already running"
            )));
        }
        if let Some(cap) = self.max_active_running {
            let running_count = map
                .values()
                .filter(|e| e.status == SubagentStatus::Running)
                .count();
            if running_count >= cap {
                return Err(CoreError::tool(
                    "spawn_subagent",
                    format!(
                        "max concurrent child subagents ({running_count}/{cap}) reached; wait via wait_subagent or cancel one with steer_subagent(cancel=true) before spawning another"
                    ),
                ));
            }
        }
        if let Some(gid) = branch_group_id.as_deref() {
            let cap = max_active_branches.clamp(1, MAX_ACTIVE_BRANCHES_PER_GROUP);
            let active_count = map
                .values()
                .filter(|e| {
                    e.status == SubagentStatus::Running
                        && e.branch_group_id.as_deref() == Some(gid)
                })
                .count();
            if active_count >= cap {
                let msg = format!(
                    "branch_group '{gid}' already has {active_count} active branches (max {cap})"
                );
                // Nested child hubs return recoverable tool errors so hitting a branch cap never
                // fatally aborts the parent worker; top-level depth-0 preserves SafetyViolation.
                if self.max_active_running.is_some() {
                    return Err(CoreError::tool("spawn_subagent", msg));
                }
                return Err(CoreError::SafetyViolation(msg));
            }
            if let Ok(mut groups) = self.branch_groups.lock() {
                let grp = groups.entry(gid.to_owned()).or_default();
                grp.converged = false;
                grp.winner_subagent_id = None;
                if !grp.members.contains(&subagent_id) {
                    grp.members.push(subagent_id.clone());
                }
            }
        }
        let preview_detail = (!task_preview.trim().is_empty()).then(|| task_preview.clone());
        map.insert(
            subagent_id.clone(),
            SubagentEntry {
                subagent_id: subagent_id.clone(),
                role: role.clone(),
                executor,
                task_preview,
                status: SubagentStatus::Running,
                steering_count: 0,
                message_count: 0,
                transport: LiveSubagentTransport::Pending {
                    pending_steers: Vec::new(),
                    cancel_requested: false,
                },
                outcome: None,
                finished_notify: Arc::new(Notify::new()),
                created_seq,
                started_at: now,
                finished_at: None,
                last_event_at: now,
                tool_calls: 0,
                last_tool: None,
                completed_seq: None,
                effective_model_tier: None,
                frontier_slot_busy: false,
                branch_group_id,
                cancel_siblings_on_success,
                branch_opt_out_converge: false,
                converge_cancelled: false,
                converge_abort_seq: None,
            },
        );
        self.record_lifecycle_event(
            &subagent_id,
            &role,
            SubagentLifecycleEventKind::Spawned,
            Some(SubagentStatus::Running),
            None,
            preview_detail,
        );
        Ok(())
    }

    pub fn record_tier_routing(
        &self,
        subagent_id: &str,
        effective_tier: ModelTier,
        frontier_slot_busy: bool,
        detail: Option<String>,
    ) {
        if let Ok(mut map) = self.entries.lock()
            && let Some(entry) = map.get_mut(subagent_id)
        {
            entry.effective_model_tier = Some(effective_tier);
            entry.frontier_slot_busy = frontier_slot_busy;
            entry.last_event_at = Instant::now();
            if let Some(detail_text) = detail {
                let role = entry.role.clone();
                let status = entry.status;
                self.record_lifecycle_event(
                    subagent_id,
                    &role,
                    SubagentLifecycleEventKind::StatusChanged,
                    Some(status),
                    None,
                    Some(detail_text),
                );
            }
        }
    }

    pub fn converge_branch_group(
        &self,
        branch_group_id: &str,
        winner_subagent_id: Option<&str>,
    ) -> Vec<String> {
        let mut cancelled = Vec::new();
        let Ok(mut map) = self.entries.lock() else {
            return cancelled;
        };
        if let Ok(mut groups) = self.branch_groups.lock() {
            let grp = groups.entry(branch_group_id.to_owned()).or_default();
            grp.converged = true;
            if let Some(winner) = winner_subagent_id {
                grp.winner_subagent_id = Some(winner.to_owned());
            }
        }
        let winner_label = winner_subagent_id.unwrap_or("manual");
        let detail = Some(format!(
            "branch_group_converged:{branch_group_id}:winner={winner_label}"
        ));
        let now = Instant::now();
        for entry in map.values_mut() {
            if entry.status != SubagentStatus::Running {
                continue;
            }
            if entry.branch_group_id.as_deref() != Some(branch_group_id) {
                continue;
            }
            if winner_subagent_id.is_some_and(|w| w == entry.subagent_id) {
                continue;
            }
            let signalled = match &mut entry.transport {
                LiveSubagentTransport::Pending {
                    cancel_requested, ..
                } => {
                    *cancel_requested = true;
                    true
                }
                LiveSubagentTransport::Native { cancel_tx, .. }
                | LiveSubagentTransport::AcpHardSteer { cancel_tx, .. }
                | LiveSubagentTransport::RoomMember { cancel_tx, .. } => {
                    let _ = cancel_tx.send(true);
                    true
                }
                LiveSubagentTransport::Closed => false,
            };
            if signalled {
                entry.converge_cancelled = true;
                entry.last_event_at = now;
                cancelled.push(entry.subagent_id.clone());
                let abort_seq = self.record_lifecycle_event(
                    &entry.subagent_id,
                    &entry.role,
                    SubagentLifecycleEventKind::Aborted,
                    Some(SubagentStatus::Aborted),
                    None,
                    detail.clone(),
                );
                entry.converge_abort_seq = Some(abort_seq);
            }
        }
        cancelled
    }

    /// Registers or attaches a live transport for `subagent_id`, flushing any queued early steers
    /// or cancellations that arrived while the background task was starting up.
    pub async fn attach_transport(
        &self,
        subagent_id: String,
        role: String,
        executor: String,
        task_preview: String,
        transport: LiveSubagentTransport,
    ) {
        type PendingNativeSteers = (Arc<dyn SessionState>, Vec<(String, String)>);
        let mut flush_native: Option<PendingNativeSteers> = None;
        let created_seq = self.seq.load(Ordering::Relaxed);
        let now = Instant::now();

        if let Ok(mut map) = self.entries.lock() {
            let existed = map.contains_key(&subagent_id);
            let (
                queued_steers,
                cancel_requested,
                existing_notify,
                started_at,
                tool_calls,
                last_tool,
                effective_model_tier,
                frontier_slot_busy,
                branch_group_id,
                cancel_siblings_on_success,
            ) = if let Some(prev) = map.get_mut(&subagent_id) {
                let prev_transport =
                    std::mem::replace(&mut prev.transport, LiveSubagentTransport::Closed);
                let notify = Arc::clone(&prev.finished_notify);
                let prev_started = prev.started_at;
                let prev_calls = prev.tool_calls;
                let prev_tool = prev.last_tool.clone();
                let prev_tier = prev.effective_model_tier;
                let prev_busy = prev.frontier_slot_busy;
                let prev_group = prev.branch_group_id.clone();
                let prev_cancel_sibs = prev.cancel_siblings_on_success;
                match prev_transport {
                    LiveSubagentTransport::Pending {
                        pending_steers,
                        cancel_requested,
                    } => (
                        pending_steers,
                        cancel_requested,
                        notify,
                        prev_started,
                        prev_calls,
                        prev_tool,
                        prev_tier,
                        prev_busy,
                        prev_group,
                        prev_cancel_sibs,
                    ),
                    _ => (
                        Vec::new(),
                        false,
                        notify,
                        prev_started,
                        prev_calls,
                        prev_tool,
                        prev_tier,
                        prev_busy,
                        prev_group,
                        prev_cancel_sibs,
                    ),
                }
            } else {
                (
                    Vec::new(),
                    false,
                    Arc::new(Notify::new()),
                    now,
                    0,
                    None,
                    None,
                    false,
                    None,
                    false,
                )
            };

            match &transport {
                LiveSubagentTransport::Native {
                    sub_session,
                    cancel_tx,
                } => {
                    if cancel_requested {
                        let _ = cancel_tx.send(true);
                    }
                    if !queued_steers.is_empty() {
                        flush_native = Some((Arc::clone(sub_session), queued_steers));
                    }
                }
                LiveSubagentTransport::AcpHardSteer {
                    steer_tx,
                    cancel_tx,
                }
                | LiveSubagentTransport::RoomMember {
                    steer_tx,
                    cancel_tx,
                } => {
                    if cancel_requested {
                        let _ = cancel_tx.send(true);
                    }
                    for (msg, _src) in queued_steers {
                        let _ = steer_tx.send(msg);
                    }
                }
                LiveSubagentTransport::Pending { .. } | LiveSubagentTransport::Closed => {}
            }

            let steering_count = map
                .get(&subagent_id)
                .map_or(0, |existing| existing.steering_count);
            let message_count = map
                .get(&subagent_id)
                .map_or(0, |existing| existing.message_count);

            let ev_kind = if existed {
                SubagentLifecycleEventKind::StatusChanged
            } else {
                SubagentLifecycleEventKind::Spawned
            };
            let ev_detail = if existed {
                Some(format!("transport_attached:{executor}"))
            } else {
                (!task_preview.trim().is_empty()).then(|| task_preview.clone())
            };

            let branch_opt_out_converge = map
                .get(&subagent_id)
                .is_some_and(|existing| existing.branch_opt_out_converge);
            let converge_cancelled = map
                .get(&subagent_id)
                .is_some_and(|existing| existing.converge_cancelled);
            let converge_abort_seq = map
                .get(&subagent_id)
                .and_then(|existing| existing.converge_abort_seq);
            map.insert(
                subagent_id.clone(),
                SubagentEntry {
                    subagent_id: subagent_id.clone(),
                    role: role.clone(),
                    executor,
                    task_preview,
                    status: SubagentStatus::Running,
                    steering_count,
                    message_count,
                    transport,
                    outcome: None,
                    finished_notify: existing_notify,
                    created_seq,
                    started_at,
                    finished_at: None,
                    last_event_at: now,
                    tool_calls,
                    last_tool,
                    completed_seq: None,
                    converge_abort_seq,
                    effective_model_tier,
                    frontier_slot_busy,
                    branch_group_id,
                    cancel_siblings_on_success,
                    branch_opt_out_converge,
                    converge_cancelled,
                },
            );
            self.record_lifecycle_event(
                &subagent_id,
                &role,
                ev_kind,
                Some(SubagentStatus::Running),
                None,
                ev_detail,
            );
        }

        if let Some((sub_session, steers)) = flush_native {
            for (msg, src) in steers {
                let _ = sub_session
                    .push_steering(SteeringMessage::new(msg, src))
                    .await;
            }
        }
    }

    pub fn finish(
        &self,
        subagent_id: &str,
        status: SubagentStatus,
        outcome: Option<SubagentOutcome>,
    ) {
        let now = Instant::now();
        let detail = outcome
            .as_ref()
            .map(|o| o.summary.trim().chars().take(160).collect::<String>())
            .filter(|s| !s.is_empty());
        let ev_kind = match status {
            SubagentStatus::Completed => SubagentLifecycleEventKind::Completed,
            SubagentStatus::Failed => SubagentLifecycleEventKind::Failed,
            SubagentStatus::Aborted => SubagentLifecycleEventKind::Aborted,
            SubagentStatus::Running => SubagentLifecycleEventKind::StatusChanged,
        };
        let (notify, is_terminal, converge_group) = if let Ok(mut map) = self.entries.lock() {
            if let Some(entry) = map.get_mut(subagent_id) {
                entry.status = status;
                entry.transport = LiveSubagentTransport::Closed;
                if let Some(ref o) = outcome {
                    if o.effective_model_tier.is_some() {
                        entry.effective_model_tier = o.effective_model_tier;
                    }
                    if o.frontier_slot_busy {
                        entry.frontier_slot_busy = true;
                    }
                    if entry.branch_group_id.is_none() && o.branch_group_id.is_some() {
                        entry.branch_group_id = o.branch_group_id.clone();
                    }
                }
                let should_converge = status == SubagentStatus::Completed
                    && outcome.as_ref().is_some_and(|o| !o.aborted)
                    && entry.cancel_siblings_on_success
                    && !entry.branch_opt_out_converge;
                let converge_gid = if should_converge {
                    entry.branch_group_id.clone()
                } else {
                    None
                };
                let skip_dup_abort =
                    status == SubagentStatus::Aborted && entry.converge_cancelled;
                entry.outcome = outcome;
                entry.last_event_at = now;
                if status.is_terminal() {
                    entry.finished_at = Some(now);
                }
                let role = entry.role.clone();
                if skip_dup_abort {
                    if status.is_terminal() && entry.completed_seq.is_none() {
                        entry.completed_seq = entry
                            .converge_abort_seq
                            .or_else(|| Some(self.latest_event_seq()));
                    }
                } else {
                    let ev_seq = self.record_lifecycle_event(
                        subagent_id,
                        &role,
                        ev_kind,
                        Some(status),
                        None,
                        detail,
                    );
                    if status.is_terminal() {
                        entry.completed_seq = Some(ev_seq);
                    }
                }
                (
                    Some(Arc::clone(&entry.finished_notify)),
                    status.is_terminal(),
                    converge_gid,
                )
            } else {
                (None, false, None)
            }
        } else {
            (None, false, None)
        };
        if let Some(gid) = converge_group {
            let _ = self.converge_branch_group(&gid, Some(subagent_id));
        }
        if let Some(n) = notify {
            n.notify_waiters();
        }
        if is_terminal {
            self.any_completion_notify.notify_waiters();
        }
        self.any_change_notify.notify_waiters();
    }

    pub async fn send_to_leader(
        &self,
        from_subagent_id: &str,
        role: &str,
        kind: SubagentMessageKind,
        content: &str,
    ) -> CoreResult<SubagentMessage> {
        if !self.is_subagent_to_leader_enabled() {
            return Err(CoreError::SafetyViolation(
                "subagent_to_leader_messaging is disabled in M11 module configuration".to_owned(),
            ));
        }
        let body = content.trim();
        if body.is_empty() {
            return Err(CoreError::tool(
                "message_leader",
                "message content must not be empty",
            ));
        }

        let seq = self.msg_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let msg = SubagentMessage {
            id: format!("submsg-{seq}"),
            from_subagent_id: from_subagent_id.to_owned(),
            role: role.to_owned(),
            kind,
            content: body.to_owned(),
            timestamp: Utc::now(),
        };

        let parent = self
            .parent_session
            .read()
            .ok()
            .and_then(|g| g.clone());
        let mut pushed_to_parent = false;
        if let Some(parent_session) = parent {
            let formatted = format!(
                "[Subagent {} ({}, {})]: {}",
                msg.from_subagent_id,
                msg.role,
                msg.kind.as_str(),
                msg.content
            );
            let source = format!("subagent:{}->leader", msg.from_subagent_id);
            if parent_session
                .push_steering(SteeringMessage::non_preemptive(formatted, source))
                .await
                .is_ok()
            {
                pushed_to_parent = true;
            }
            let payload_json = serde_json::to_string(&msg).unwrap_or_else(|_| msg.content.clone());
            let _ = parent_session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string(msg.from_subagent_id.clone()),
                    ExecutorKind::Native,
                    EventPayload::ExternalAgentOutput {
                        executor_id: msg.from_subagent_id.clone(),
                        stream: "subagent_message".to_owned(),
                        content: payload_json,
                        is_final: false,
                    },
                ))
                .await;
        }

        let now = Instant::now();
        let msg_preview: String = msg.content.chars().take(120).collect();
        let detail = Some(format!("[{}] {msg_preview}", msg.kind.as_str()));
        let mut immediate_converge_gid: Option<String> = None;
        if let Ok(mut map) = self.entries.lock() {
            let status = if let Some(entry) = map.get_mut(from_subagent_id) {
                entry.message_count = entry.message_count.saturating_add(1);
                entry.last_event_at = now;
                match msg.kind {
                    SubagentMessageKind::DeadEnd => {
                        entry.branch_opt_out_converge = true;
                    }
                    SubagentMessageKind::Converged => {
                        entry.branch_opt_out_converge = false;
                        if entry.cancel_siblings_on_success {
                            immediate_converge_gid = entry.branch_group_id.clone();
                        }
                    }
                    _ => {}
                }
                Some(entry.status)
            } else {
                None
            };
            self.record_lifecycle_event(
                from_subagent_id,
                role,
                SubagentLifecycleEventKind::MessageToLeader,
                status,
                None,
                detail,
            );
        }
        if let Some(gid) = immediate_converge_gid {
            let _ = self.converge_branch_group(&gid, Some(from_subagent_id));
        }
        if let Ok(mut inbox) = self.inbox.lock() {
            inbox.push_back(LeaderInboxItem {
                message: msg.clone(),
                pushed_to_parent_session: pushed_to_parent,
                delivered_to_wait: false,
            });
        }
        self.inbox_notify.notify_waiters();
        self.any_change_notify.notify_waiters();
        Ok(msg)
    }

    fn resolve_target_key_locked(
        map: &BTreeMap<String, SubagentEntry>,
        target: &str,
        running_only: bool,
    ) -> Option<String> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(entry) = map.get(trimmed)
            && (!running_only || entry.status == SubagentStatus::Running)
        {
            return Some(entry.subagent_id.clone());
        }
        let norm = trimmed.to_ascii_lowercase();
        let stripped = norm.strip_prefix("subagent-").unwrap_or(&norm);
        map.values()
            .filter(|e| !running_only || e.status == SubagentStatus::Running)
            .filter(|e| {
                let role_norm = e.role.to_ascii_lowercase();
                role_norm == norm
                    || role_norm == stripped
                    || e.subagent_id.eq_ignore_ascii_case(trimmed)
            })
            .max_by_key(|e| e.created_seq)
            .map(|e| e.subagent_id.clone())
    }

    pub async fn steer_subagent(
        &self,
        target: &str,
        message: &str,
        source: &str,
    ) -> CoreResult<SteerDeliveryResult> {
        if !self.is_leader_to_subagent_enabled() {
            return Err(CoreError::SafetyViolation(
                "leader_to_subagent_steering is disabled in M11 module configuration".to_owned(),
            ));
        }
        let body = message.trim();
        if body.is_empty() {
            return Err(CoreError::tool(
                "steer_subagent",
                "steering message must not be empty",
            ));
        }

        enum Action {
            Pending {
                subagent_id: String,
                role: String,
            },
            Native {
                subagent_id: String,
                role: String,
                sub_session: Arc<dyn SessionState>,
            },
            Acp {
                subagent_id: String,
                role: String,
                steer_tx: mpsc::UnboundedSender<String>,
            },
            RoomMember {
                subagent_id: String,
                role: String,
                steer_tx: mpsc::UnboundedSender<String>,
            },
        }

        let action = {
            let mut map = self
                .entries
                .lock()
                .map_err(|_| CoreError::InvalidState("subagent comm hub lock poisoned".to_owned()))?;
            let Some(key) = Self::resolve_target_key_locked(&map, target, true) else {
                return Err(CoreError::NotFound(format!(
                    "no running subagent matching '{target}'"
                )));
            };
            let entry = map
                .get_mut(&key)
                .ok_or_else(|| CoreError::NotFound(format!("subagent '{target}' not found")))?;
            entry.steering_count = entry.steering_count.saturating_add(1);
            entry.last_event_at = Instant::now();
            let subagent_id = entry.subagent_id.clone();
            let role = entry.role.clone();
            match &mut entry.transport {
                LiveSubagentTransport::Pending { pending_steers, .. } => {
                    pending_steers.push((body.to_owned(), source.to_owned()));
                    Action::Pending { subagent_id, role }
                }
                LiveSubagentTransport::Native { sub_session, .. } => Action::Native {
                    subagent_id,
                    role,
                    sub_session: Arc::clone(sub_session),
                },
                LiveSubagentTransport::AcpHardSteer { steer_tx, .. } => Action::Acp {
                    subagent_id,
                    role,
                    steer_tx: steer_tx.clone(),
                },
                LiveSubagentTransport::RoomMember { steer_tx, .. } => Action::RoomMember {
                    subagent_id,
                    role,
                    steer_tx: steer_tx.clone(),
                },
                LiveSubagentTransport::Closed => {
                    return Err(CoreError::NotFound(format!(
                        "subagent '{subagent_id}' is no longer running"
                    )));
                }
            }
        };

        let result = match action {
            Action::Pending { subagent_id, role } => SteerDeliveryResult {
                subagent_id,
                role,
                mode: "queued_pending_start".to_owned(),
            },
            Action::Native {
                subagent_id,
                role,
                sub_session,
            } => {
                sub_session
                    .push_steering(SteeringMessage::new(
                        body.to_owned(),
                        format!("{source}->{subagent_id}"),
                    ))
                    .await?;
                SteerDeliveryResult {
                    subagent_id,
                    role,
                    mode: "native_live_steering".to_owned(),
                }
            }
            Action::Acp {
                subagent_id,
                role,
                steer_tx,
            } => {
                steer_tx.send(body.to_owned()).map_err(|_| {
                    CoreError::InvalidState(format!(
                        "ACP hard-steering channel closed for subagent '{subagent_id}'"
                    ))
                })?;
                SteerDeliveryResult {
                    subagent_id,
                    role,
                    mode: "acp_hard_steering".to_owned(),
                }
            }
            Action::RoomMember {
                subagent_id,
                role,
                steer_tx,
            } => {
                steer_tx.send(body.to_owned()).map_err(|_| {
                    CoreError::InvalidState(format!(
                        "room member steering channel closed for subagent '{subagent_id}'"
                    ))
                })?;
                SteerDeliveryResult {
                    subagent_id,
                    role,
                    mode: "room_member_steering".to_owned(),
                }
            }
        };

        let steer_preview: String = body.chars().take(120).collect();
        self.record_lifecycle_event(
            &result.subagent_id,
            &result.role,
            SubagentLifecycleEventKind::Steered,
            Some(SubagentStatus::Running),
            None,
            Some(format!("mode={} {steer_preview}", result.mode)),
        );

        if let Some(parent_session) = self.parent_session.read().ok().and_then(|g| g.clone()) {
            let _ = parent_session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string(result.subagent_id.clone()),
                    ExecutorKind::Native,
                    EventPayload::SteeringInject {
                        content: format!("@{} {}", result.subagent_id, body),
                        source: format!("{source}->{} ({})", result.subagent_id, result.mode),
                    },
                ))
                .await;
        }

        Ok(result)
    }

    pub fn cancel_subagent(&self, target: &str) -> Option<String> {
        let mut map = self.entries.lock().ok()?;
        let key = Self::resolve_target_key_locked(&map, target, true)?;
        let entry = map.get_mut(&key)?;
        match &mut entry.transport {
            LiveSubagentTransport::Pending {
                cancel_requested, ..
            } => {
                *cancel_requested = true;
            }
            LiveSubagentTransport::Native { cancel_tx, .. }
            | LiveSubagentTransport::AcpHardSteer { cancel_tx, .. }
            | LiveSubagentTransport::RoomMember { cancel_tx, .. } => {
                let _ = cancel_tx.send(true);
            }
            LiveSubagentTransport::Closed => return None,
        }
        Some(entry.subagent_id.clone())
    }

    /// Signals cancellation to every currently `Running` subagent tracked by this hub.
    pub fn cancel_all_running(&self) -> Vec<String> {
        let Ok(mut map) = self.entries.lock() else {
            return Vec::new();
        };
        let mut cancelled = Vec::new();
        for entry in map.values_mut() {
            if entry.status != SubagentStatus::Running {
                continue;
            }
            let signalled = match &mut entry.transport {
                LiveSubagentTransport::Pending {
                    cancel_requested, ..
                } => {
                    *cancel_requested = true;
                    true
                }
                LiveSubagentTransport::Native { cancel_tx, .. }
                | LiveSubagentTransport::AcpHardSteer { cancel_tx, .. }
                | LiveSubagentTransport::RoomMember { cancel_tx, .. } => {
                    let _ = cancel_tx.send(true);
                    true
                }
                LiveSubagentTransport::Closed => false,
            };
            if signalled {
                cancelled.push(entry.subagent_id.clone());
            }
        }
        cancelled
    }

    /// Drains proactive subagent messages that were not pushed to a `parent_session` (used by
    /// `MultiAgentOrchestratorPlugin::before_model` as a fallback delivery guarantee).
    pub fn drain_unpushed_leader_messages(&self) -> Vec<SubagentMessage> {
        let Ok(mut inbox) = self.inbox.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in inbox.iter_mut() {
            if !item.pushed_to_parent_session {
                item.pushed_to_parent_session = true;
                out.push(item.message.clone());
            }
        }
        out
    }

    fn take_undelivered_messages(&self, filter_id: Option<&str>) -> Vec<SubagentMessage> {
        let Ok(mut inbox) = self.inbox.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in inbox.iter_mut() {
            if item.delivered_to_wait {
                continue;
            }
            if let Some(id) = filter_id
                && item.message.from_subagent_id != id
                && !item.message.role.eq_ignore_ascii_case(id)
            {
                continue;
            }
            item.delivered_to_wait = true;
            out.push(item.message.clone());
        }
        out
    }

    pub fn snapshot(&self, target: Option<&str>) -> Vec<SubagentSnapshot> {
        let Ok(map) = self.entries.lock() else {
            return Vec::new();
        };
        if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(key) = Self::resolve_target_key_locked(&map, t, false)
                && let Some(entry) = map.get(&key)
            {
                return vec![entry.snapshot()];
            }
            return Vec::new();
        }
        map.values().map(SubagentEntry::snapshot).collect()
    }

    fn snapshot_with_completion_check(
        &self,
        filter: Option<&str>,
        after_seq: Option<u64>,
    ) -> (Vec<SubagentSnapshot>, bool) {
        let now = Instant::now();
        let Ok(map) = self.entries.lock() else {
            return (Vec::new(), false);
        };
        let ring_reset = after_seq.is_some_and(|cursor| {
            self.event_ring
                .lock()
                .map(|ring| cursor > ring.latest_seq)
                .unwrap_or(false)
        });
        let delivered_guard = if after_seq.is_none() {
            self.delivered_terminal_summaries.lock().ok()
        } else {
            None
        };
        let matches_new_completion = |entry: &SubagentEntry| -> bool {
            if !entry.status.is_terminal() {
                return false;
            }
            match after_seq {
                Some(cursor) => {
                    ring_reset || entry.completed_seq.is_some_and(|seq| seq > cursor)
                }
                None => match (entry.completed_seq, delivered_guard.as_ref()) {
                    (Some(seq), Some(set)) => !set.contains(&(entry.subagent_id.clone(), seq)),
                    _ => true,
                },
            }
        };
        if let Some(t) = filter {
            if let Some(key) = Self::resolve_target_key_locked(&map, t, false)
                && let Some(entry) = map.get(&key)
            {
                return (vec![entry.snapshot_at(now)], matches_new_completion(entry));
            }
            return (Vec::new(), false);
        }
        let mut subs = Vec::with_capacity(map.len());
        let mut has_new_completion = false;
        for entry in map.values() {
            if matches_new_completion(entry) {
                has_new_completion = true;
            }
            subs.push(entry.snapshot_at(now));
        }
        (subs, has_new_completion)
    }

    /// Waits reactively until any single matching subagent transitions to a terminal state
    /// (`Completed`, `Failed`, or `Aborted`), or until `timeout` expires.
    pub async fn wait_any_completion(
        &self,
        target: Option<&str>,
        timeout: Duration,
    ) -> CoreResult<WaitSubagentResult> {
        self.wait_for_with_options(target, timeout, false, true, None)
            .await
    }

    pub async fn wait_for(
        &self,
        target: Option<&str>,
        timeout: Duration,
        wake_on_message: bool,
    ) -> CoreResult<WaitSubagentResult> {
        self.wait_for_with_options(target, timeout, wake_on_message, false, None)
            .await
    }

    /// Extended reactive wait supporting single-worker completion wake-up (`wait_any`) and
    /// monotonic lifecycle event ring cursors (`after_seq`).
    pub async fn wait_for_with_options(
        &self,
        target: Option<&str>,
        timeout: Duration,
        wake_on_message: bool,
        wait_any: bool,
        after_seq: Option<u64>,
    ) -> CoreResult<WaitSubagentResult> {
        let deadline = tokio::time::Instant::now() + timeout;
        let filter = target.map(str::trim).filter(|s| !s.is_empty());
        let mut accumulated_messages = Vec::new();

        let build_result = |completed: bool,
                            timed_out: bool,
                            subagents: Vec<SubagentSnapshot>,
                            messages: Vec<SubagentMessage>| {
            let any_completed = subagents.iter().any(|s| s.status.is_terminal());
            let (events, latest_seq, events_reset) = match after_seq {
                Some(cursor) => {
                    let slice = self.events_since(cursor);
                    (slice.events, slice.latest_seq, slice.reset)
                }
                None => (Vec::new(), self.latest_event_seq(), false),
            };
            WaitSubagentResult {
                completed,
                timed_out,
                subagents,
                messages,
                any_completed,
                events,
                latest_seq,
                events_reset,
                omitted_historical_subagents: 0,
            }
        };

        loop {
            // Enable notifications BEFORE inspecting hub state to eliminate lost-wakeup races.
            let change_fut = self.any_change_notify.notified();
            let completion_fut = self.any_completion_notify.notified();
            let inbox_fut = self.inbox_notify.notified();
            tokio::pin!(change_fut);
            tokio::pin!(completion_fut);
            tokio::pin!(inbox_fut);
            change_fut.as_mut().enable();
            completion_fut.as_mut().enable();
            inbox_fut.as_mut().enable();

            accumulated_messages.extend(self.take_undelivered_messages(filter));
            let (subagents, has_new_completion) =
                self.snapshot_with_completion_check(filter, after_seq);
            let has_running = subagents
                .iter()
                .any(|s| s.status == SubagentStatus::Running);

            if !has_running {
                return Ok(build_result(
                    !subagents.is_empty(),
                    false,
                    subagents,
                    accumulated_messages,
                ));
            }
            if wait_any && has_new_completion {
                return Ok(build_result(
                    false,
                    false,
                    subagents,
                    accumulated_messages,
                ));
            }
            if wake_on_message && !accumulated_messages.is_empty() {
                return Ok(build_result(
                    false,
                    false,
                    subagents,
                    accumulated_messages,
                ));
            }

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok(build_result(
                    false,
                    true,
                    subagents,
                    accumulated_messages,
                ));
            }

            tokio::select! {
                _ = &mut completion_fut, if wait_any => {}
                _ = &mut change_fut => {}
                _ = &mut inbox_fut, if wake_on_message => {}
                _ = tokio::time::sleep(remaining) => {
                    accumulated_messages.extend(self.take_undelivered_messages(filter));
                    let (final_subs, has_new_completion) =
                        self.snapshot_with_completion_check(filter, after_seq);
                    let still_running = final_subs
                        .iter()
                        .any(|s| s.status == SubagentStatus::Running);
                    let timed_out = still_running && !(wait_any && has_new_completion);
                    return Ok(build_result(
                        !still_running && !final_subs.is_empty(),
                        timed_out,
                        final_subs,
                        accumulated_messages,
                    ));
                }
            }
        }
    }
}
