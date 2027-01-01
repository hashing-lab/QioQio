use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, BudgetLimits, CapabilityFilter, CoreResult, EngineConfig, ExecutorKind,
    ExecutorKindTag, HarnessPlugin, LlmProvider, SandboxHandle, SandboxProvider, SessionState,
    TokenUsage, ToolContext, ToolRegistry,
};
use qioqio_llm::RateLimitTracker;
use qioqio_tools::subagent::ModelTier;
use qioqio_tools::{AutoDetachConfig, MuxConfig, SubagentOutcome, SubagentRequest};
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::effort_policy::EffortPolicyConfig;
use super::frontier_pump::FrontierPumpConfig;
use super::reasoning_pacing::{CampaignPacingBoard, ReasoningPacingConfig};
use crate::m02_progressive_skills::StaticSkillCommandGuardPlugin;
use crate::m04_state_blackboard::{DeliverableRecord, StateBlackboardPlugin};
use crate::m07_deterministic_verifier::VerifierCommand;
use crate::m08_clean_critic::{DevilsAdvocateVerifier, FalsificationReport};
use crate::m13_output_compressor::OutputCompressorPlugin;
use crate::m14_frontier_ledger::{DetachedLeaseManager, FrontierLedgerPlugin};

pub const PLUGIN_ID: &str = "m11_multi_agent_orchestrator";
pub const DEFAULT_MAX_FRONTIER_SLOTS: usize = 2;
pub const DEFAULT_MAX_ACTIVE_BRANCHES_PER_GROUP: usize = 3;
pub const DEFAULT_MAX_SUBAGENT_DEPTH: u8 = 1;
pub const HARD_MAX_SUBAGENT_DEPTH: u8 = 2;
pub const DEFAULT_MAX_CONCURRENT_CHILD_SUBAGENTS: usize = 3;
pub const HARD_MAX_CONCURRENT_CHILD_SUBAGENTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "topology", rename_all = "snake_case")]
pub enum OrchestrationTopology {
    Single,
    OrchestratorWorker,
    BlackboardSwarm,
    GroupDebate { max_rounds: u8 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityFilterSnapshot {
    pub requires_mcp: Option<bool>,
    pub requires_streaming: Option<bool>,
    pub requires_blackboard: Option<bool>,
    pub required_role: Option<String>,
    pub required_tool: Option<String>,
}

impl From<&CapabilityFilterSnapshot> for CapabilityFilter {
    fn from(snap: &CapabilityFilterSnapshot) -> Self {
        Self {
            requires_mcp: snap.requires_mcp,
            requires_streaming: snap.requires_streaming,
            requires_blackboard: snap.requires_blackboard,
            required_role: snap.required_role.clone(),
            required_tool: snap.required_tool.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubtaskSpec {
    pub key: String,
    pub prompt: String,
    pub role: String,
    pub preferred_kind: Option<ExecutorKindTag>,
    #[serde(default)]
    pub capability_filter: CapabilityFilterSnapshot,
    #[serde(default = "default_claim_lease_secs")]
    pub claim_lease_secs: u64,
}

fn default_claim_lease_secs() -> u64 {
    120
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrchestrationRequest {
    pub goal: String,
    pub topology: Option<OrchestrationTopology>,
    #[serde(default)]
    pub subtasks: Vec<SubtaskSpec>,
    pub verifiability: f64,
    pub parallelizability: f64,
    pub write_coupling: f64,
    pub side_effect_risk: f64,
    #[serde(default)]
    pub needs_debate: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerOutcomeRecord {
    pub subtask_key: String,
    pub executor_id: String,
    pub executor_kind: ExecutorKind,
    pub outcome: AgentRunOutcome,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrchestrationResult {
    pub selected_topology: OrchestrationTopology,
    pub rounds_executed: u8,
    pub worker_outcomes: Vec<WorkerOutcomeRecord>,
    pub final_summary: String,
    pub minority_dissents: Vec<String>,
    pub total_usage: TokenUsage,
}

fn default_true() -> bool {
    true
}

/// Optional layout and compression controls for cold-worker `<frontier_probe_slice>`
/// projection. Defaults preserve full mission text and full evidence expansion while
/// enabling the clean inverted-pyramid (`focus` -> `reference` -> `action_contract`) layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceLayoutConfig {
    /// When `Some(n)`, expands only the top `n` highest-priority evidence items in full and
    /// renders remaining items as compact single-line pointers (`id | kind | surface | spill_path`).
    /// When `None`, preserves full expansion across all ranked evidence items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_expanded_evidence_items: Option<usize>,
    /// When `Some(n)` and `mission_context` exceeds `n` characters, spills the full mission text
    /// to disk (in `artifacts_dir` or `work_dir`) and projects a concise digest + `full_path`.
    /// When `None`, preserves the full mission prompt verbatim up to `max_mission_context_chars`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mission_digest_chars: Option<usize>,
    /// Enables explicit inverted-pyramid framing (`focus:` -> `reference` -> `action_contract:`).
    #[serde(default = "default_true")]
    pub inverted_pyramid_layout: bool,
}

impl Default for SliceLayoutConfig {
    fn default() -> Self {
        Self {
            max_expanded_evidence_items: None,
            max_mission_digest_chars: None,
            inverted_pyramid_layout: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MultiAgentOrchestratorConfig {
    pub default_model: String,
    pub default_static_prefix: String,
    pub default_budget: BudgetLimits,
    pub multi_agent_projection: bool,
    pub projection_top_k: usize,
    pub default_lease_secs: u64,
    #[serde(default = "default_true")]
    pub subagent_to_leader_messaging: bool,
    #[serde(default = "default_true")]
    pub leader_to_subagent_steering: bool,
}

impl Default for MultiAgentOrchestratorConfig {
    fn default() -> Self {
        Self {
            default_model: "default".to_owned(),
            default_static_prefix: "You are a collaborative engineering agent.".to_owned(),
            default_budget: BudgetLimits::default(),
            multi_agent_projection: false,
            projection_top_k: 10,
            default_lease_secs: 120,
            subagent_to_leader_messaging: true,
            leader_to_subagent_steering: true,
        }
    }
}

#[async_trait]
pub trait AcpSubagentDelegate: Send + Sync {
    async fn spawn_acp(
        &self,
        adapter_name: &str,
        ctx: &ToolContext,
        req: SubagentRequest,
    ) -> CoreResult<SubagentOutcome>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomMemberMemoryAction {
    #[default]
    Inspect,
    Compact,
    Rewrite,
    Clear,
    NewSession,
}

impl RoomMemberMemoryAction {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "inspect" | "read" | "status" => Some(Self::Inspect),
            "compact" | "compress" => Some(Self::Compact),
            "rewrite" | "edit" | "modify" | "replace" | "set" => Some(Self::Rewrite),
            "clear" | "wipe" | "reset" => Some(Self::Clear),
            "new_session" | "fresh_session" | "restart" => Some(Self::NewSession),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::Compact => "compact",
            Self::Rewrite => "rewrite",
            Self::Clear => "clear",
            Self::NewSession => "new_session",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMemberMemoryRequest {
    pub action: RoomMemberMemoryAction,
    /// Curated replacement memory (`rewrite`), optional custom compaction summary (`compact`),
    /// or optional seed briefing (`new_session`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// Optional number of trailing active messages to retain during `compact` or `rewrite`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_recent: Option<usize>,
    /// Optional target token budget hint for `compact`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tokens: Option<usize>,
    /// When `true` and the target member is currently running a turn, cancel its active turn
    /// before mutating its memory/session. Default `false` fails closed when busy.
    #[serde(default)]
    pub force: bool,
    /// When `true`, reset the member's room feed watermark to `0` so older public `<room_delta>`
    /// entries replay on its next turn. Default `false` advances the watermark to latest seq.
    #[serde(default)]
    pub replay_room_history: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMemberMemoryEntryPreview {
    pub index: usize,
    pub role: String,
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMemberMemoryOutcome {
    pub member_id: String,
    pub handle: String,
    pub executor: String,
    pub action: RoomMemberMemoryAction,
    pub applied: bool,
    pub runtime_active: bool,
    pub is_busy: bool,
    pub before_messages: usize,
    pub after_messages: usize,
    pub before_estimated_tokens: u64,
    pub after_estimated_tokens: u64,
    pub last_seen_seq: u64,
    pub room_latest_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_session_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_messages: Vec<RoomMemberMemoryEntryPreview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Optional dual-tier bridge allowing M11's Lead orchestrator to dispatch, steer, and manage
/// persistent named Multi-Agent Room members via `spawn_subagent` / `steer_subagent` /
/// `wait_subagent` / `manage_room_member_memory`.
#[async_trait]
pub trait RoomMemberDispatcher: Send + Sync {
    fn has_member(&self, handle_or_role: &str) -> bool;
    fn members_summary(&self) -> String;
    async fn dispatch_member(
        &self,
        handle: &str,
        req: &SubagentRequest,
        force_read_only: bool,
        cancel: tokio_util::sync::CancellationToken,
    ) -> CoreResult<SubagentOutcome>;
    async fn steer_member(
        &self,
        handle: &str,
        message: Option<&str>,
        cancel: bool,
    ) -> CoreResult<bool>;
    async fn manage_member_memory(
        &self,
        handle: &str,
        _req: &RoomMemberMemoryRequest,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> CoreResult<RoomMemberMemoryOutcome> {
        Err(qioqio_core::CoreError::InvalidState(format!(
            "member memory management is not supported for '@{handle}'"
        )))
    }
}

/// Bridges an optional `watch::Receiver<bool>` cancellation signal from [`ToolContext::cancel`]
/// into a [`tokio_util::sync::CancellationToken`], automatically aborting its tiny relay task on drop.
pub(crate) struct ScopedCancelBridge {
    token: tokio_util::sync::CancellationToken,
    relay: Option<tokio::task::JoinHandle<()>>,
}

impl ScopedCancelBridge {
    pub(crate) fn from_watch(cancel: Option<tokio::sync::watch::Receiver<bool>>) -> Self {
        let token = tokio_util::sync::CancellationToken::new();
        let Some(mut rx) = cancel else {
            return Self { token, relay: None };
        };
        if *rx.borrow() {
            token.cancel();
            return Self { token, relay: None };
        }
        let t = token.clone();
        let relay = tokio::spawn(async move {
            loop {
                if *rx.borrow() {
                    t.cancel();
                    break;
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
        Self {
            token,
            relay: Some(relay),
        }
    }

    pub(crate) fn token(&self) -> tokio_util::sync::CancellationToken {
        self.token.clone()
    }
}

impl Drop for ScopedCancelBridge {
    fn drop(&mut self) {
        if let Some(handle) = self.relay.take() {
            handle.abort();
        }
    }
}

pub(crate) type RoomDispatcherSlot = Arc<RwLock<Option<Arc<dyn RoomMemberDispatcher>>>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CtfCandidateDeliverable {
    pub name: String,
    pub kind: String,
    pub value: String,
    #[serde(default)]
    pub evidence_event_id: Option<String>,
    #[serde(default)]
    pub from_facts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CtfVerificationOutcome {
    pub passed: bool,
    pub verifier: String,
    pub detail: String,
    #[serde(default)]
    pub verification_event_id: Option<String>,
}

#[async_trait]
pub trait CtfDeliverableVerifier: Send + Sync {
    async fn verify_candidate(
        &self,
        candidate: &CtfCandidateDeliverable,
        work_dir: &Path,
        sandbox: Option<&Arc<dyn SandboxProvider>>,
        sandbox_handle: Option<&SandboxHandle>,
    ) -> CoreResult<CtfVerificationOutcome>;
}

/// Template used by `spawn_subagent` (`run_native_engine`) to mint an isolated
/// per-subagent `MuxSessionManager` so concurrent subagents never leak `[Background Jobs]`,
/// collide on `mux_session` IDs, share `max_background_jobs` quotas, or leave orphan
/// processes behind after exit/cancellation.
#[derive(Clone, Debug)]
pub struct SubagentMuxTemplate {
    pub mux_config: MuxConfig,
    pub auto_detach: Option<AutoDetachConfig>,
    pub unsandboxed_fallback: bool,
    /// When true, external `mux_session` processes (`tmux`/`rmux`) stay alive on subagent
    /// exit and are reported in the outcome handoff manifest for seamless successor handoff.
    pub preserve_processes_on_exit: bool,
}

#[derive(Clone)]
pub struct NativeSubagentRuntime {
    pub llm: Arc<dyn LlmProvider>,
    /// Optional dedicated LLM provider (with its own `PrefixStabilityGuard`) used by
    /// `FrontierPump` cold probes so `spawn_subagent`'s `message_leader`-augmented tool
    /// registry can never collide with `FrontierPump`'s prefix baseline.
    pub probe_llm: Option<Arc<dyn LlmProvider>>,
    /// Optional per-tier LLM providers (`fast`, `default`, `frontier`). Unconfigured tiers
    /// silently fall back to `llm` (`default`).
    pub tier_llms: BTreeMap<ModelTier, Arc<dyn LlmProvider>>,
    /// Optional per-tier primary model identifiers so `AgentTask.model` and model-scoped
    /// reasoning guards match the Worker tier's actual model rather than the leader's.
    pub tier_models: BTreeMap<ModelTier, String>,
    /// Optional per-tier LLM environment overrides (`QIOQIO_LLM_*`) applied to spawned child
    /// `ExecutionContext.env` so Worker web tools inherit their own tier's provider/key.
    pub tier_envs: BTreeMap<ModelTier, BTreeMap<String, String>>,
    pub tool_registry: Arc<RwLock<ToolRegistry>>,
    pub base_plugins: Vec<Arc<dyn HarnessPlugin>>,
    pub engine_config: EngineConfig,
    pub route_read_only_to_fast_model: bool,
    /// When set, each spawned subagent receives its own isolated `MuxSessionManager`
    /// rebound into `bash_pty`, `mux_session`, and a fresh per-subagent `M13` compressor,
    /// with deterministic `cleanup_all()` on subagent exit.
    pub subagent_mux_template: Option<SubagentMuxTemplate>,
    /// Optional `M13` template cloned fresh per spawned subagent (fresh `FingerprintTracker`,
    /// disabled outer slot clock, and bound to the subagent's isolated `MuxSessionManager`).
    pub output_compressor: Option<Arc<OutputCompressorPlugin>>,
    /// Optional directory for persisting subagent `events.jsonl` and `meta.json` to support
    /// opt-in `resume_subagent_id` sticky resume.
    pub subagent_logs_dir: Option<PathBuf>,
}

impl NativeSubagentRuntime {
    pub fn new(
        llm: Arc<dyn LlmProvider>,
        tool_registry: Arc<RwLock<ToolRegistry>>,
    ) -> Self {
        Self {
            llm,
            probe_llm: None,
            tier_llms: BTreeMap::new(),
            tier_models: BTreeMap::new(),
            tier_envs: BTreeMap::new(),
            tool_registry,
            base_plugins: Vec::new(),
            engine_config: EngineConfig::default(),
            route_read_only_to_fast_model: false,
            subagent_mux_template: None,
            output_compressor: None,
            subagent_logs_dir: None,
        }
    }

    pub fn with_probe_llm(mut self, probe_llm: Arc<dyn LlmProvider>) -> Self {
        self.probe_llm = Some(probe_llm);
        self
    }

    pub fn with_tier_llm(mut self, tier: ModelTier, llm: Arc<dyn LlmProvider>) -> Self {
        self.tier_llms.insert(tier, llm);
        self
    }

    pub fn with_tier_model(mut self, tier: ModelTier, model: impl Into<String>) -> Self {
        let model = model.into();
        if !model.trim().is_empty() {
            self.tier_models.insert(tier, model);
        }
        self
    }

    pub fn with_tier_env(mut self, tier: ModelTier, env: BTreeMap<String, String>) -> Self {
        if !env.is_empty() {
            self.tier_envs.insert(tier, env);
        }
        self
    }

    pub fn with_subagent_logs_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.subagent_logs_dir = Some(dir.into());
        self
    }

    pub fn with_base_plugins(mut self, plugins: Vec<Arc<dyn HarnessPlugin>>) -> Self {
        self.base_plugins = plugins;
        self
    }

    pub fn with_engine_config(mut self, engine_config: EngineConfig) -> Self {
        self.engine_config = engine_config;
        self
    }

    pub fn with_subagent_mux_template(mut self, template: SubagentMuxTemplate) -> Self {
        self.subagent_mux_template = Some(template);
        self
    }

    pub fn with_output_compressor(mut self, compressor: Arc<OutputCompressorPlugin>) -> Self {
        self.output_compressor = Some(compressor);
        self
    }
}

#[derive(Clone)]
pub struct OrchestratorRuntimeOptions {
    pub max_concurrent_workers: usize,
    pub rate_limit_tracker: Arc<RateLimitTracker>,
    pub rate_limit_serialize_threshold: u32,
    pub default_hypothesis_timeout_secs: u64,
    pub subagent_max_steps: u32,
    pub subagent_max_token_budget_pct: u8,
    pub expose_spawn_subagent_tool: bool,
    pub expose_subagent_budget_controls: bool,
    pub enable_frontier_pump: bool,
    pub frontier_pump_config: FrontierPumpConfig,
    /// Optional layout/compression overrides applied to cold-worker `<frontier_probe_slice>` prompts.
    pub slice_layout: SliceLayoutConfig,
    /// Optional larger slice byte budget for escalated `Focus` workers (`None` uses probe budget).
    pub focus_slice_chars: Option<usize>,
    /// Per-role reasoning effort, stagnation escalation, and malformed-tool recovery policy (D9: default OFF).
    pub effort_policy: EffortPolicyConfig,
    /// Dual-watermark reasoning pacing & cold-start anchor config (D9: default OFF).
    pub reasoning_pacing: ReasoningPacingConfig,
    /// Campaign-scoped EMA pacing board shared across cold workers when pacing is enabled.
    pub pacing_board: Option<Arc<CampaignPacingBoard>>,
    pub native_runtime: Option<NativeSubagentRuntime>,
    pub acp_delegate: Option<Arc<dyn AcpSubagentDelegate>>,
    pub room_dispatcher: Option<Arc<dyn RoomMemberDispatcher>>,
    pub devils_advocate: Option<Arc<dyn DevilsAdvocateVerifier>>,
    pub sandbox_provider: Option<Arc<dyn SandboxProvider>>,
    pub parent_session: Option<Arc<dyn SessionState>>,
    pub blackboard_plugin: Option<Arc<StateBlackboardPlugin>>,
    pub frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
    pub lease_manager: Option<Arc<DetachedLeaseManager>>,
    pub liveness_tracker: Option<Arc<crate::state_bridge::LivenessTracker>>,
    /// Skill-declared prohibitions reinforced dynamically after `ReasoningPhaseGuard` salvages.
    pub reasoning_prohibitions: Vec<String>,
    /// Shared epoch-0 static skill command & recency imprint guard mounted in cold workers.
    pub static_skill_guard: Option<Arc<StaticSkillCommandGuardPlugin>>,
    pub ctf_verifier_command: Option<VerifierCommand>,
    pub ctf_deliverable_verifier: Option<Arc<dyn CtfDeliverableVerifier>>,
    /// Maximum concurrent `ModelTier::Frontier` subagent slots (default `2`; saturated slots
    /// gracefully degrade to `ModelTier::Default`).
    pub max_frontier_slots: usize,
    /// Enables opt-in worker sticky resume via `resume_subagent_id` (default `false`).
    pub sticky_resume_enabled: bool,
    /// Enables opt-in hypothesis branching via `branch_group_id` (default `false`).
    pub hypothesis_branching_enabled: bool,
    /// Maximum active `Running` branches per `branch_group_id` (default `3`, hard-clamped `1..=3`).
    pub max_active_branches_per_group: usize,
    /// Default strategy for `spawn_subagent` when omitted by the caller (default `StaticSearch`).
    pub subagent_default_strategy: qioqio_tools::SubagentStrategy,
    /// Maximum subagent nesting depth (`1` = top-level only; `2` = depth-1 `compile_exec` workers
    /// may spawn leaf depth-2 helpers; hard-clamped `1..=2`).
    pub max_subagent_depth: u8,
    /// Maximum concurrent active child subagents per depth-1 worker (default `3`, clamped `1..=4`).
    pub max_concurrent_child_subagents: usize,
    /// Additional case-insensitive environment variable prefixes protected from override by
    /// nested (`depth >= 2`) subagents (`QIOQIO_*` is always protected).
    pub protected_nested_env_prefixes: Vec<String>,
}

impl Default for OrchestratorRuntimeOptions {
    fn default() -> Self {
        Self {
            max_concurrent_workers: 4,
            rate_limit_tracker: Arc::new(RateLimitTracker::new()),
            rate_limit_serialize_threshold: 1,
            default_hypothesis_timeout_secs: 120,
            subagent_max_steps: qioqio_tools::DEFAULT_SUBAGENT_MAX_STEPS,
            subagent_max_token_budget_pct: qioqio_tools::MAX_SUBAGENT_TOKEN_BUDGET_PCT,
            expose_spawn_subagent_tool: false,
            expose_subagent_budget_controls: false,
            enable_frontier_pump: false,
            frontier_pump_config: FrontierPumpConfig::default(),
            slice_layout: SliceLayoutConfig::default(),
            focus_slice_chars: None,
            effort_policy: EffortPolicyConfig::default(),
            reasoning_pacing: ReasoningPacingConfig::default(),
            pacing_board: None,
            native_runtime: None,
            acp_delegate: None,
            room_dispatcher: None,
            devils_advocate: None,
            sandbox_provider: None,
            parent_session: None,
            blackboard_plugin: None,
            frontier_ledger: None,
            lease_manager: None,
            liveness_tracker: None,
            reasoning_prohibitions: Vec::new(),
            static_skill_guard: None,
            ctf_verifier_command: None,
            ctf_deliverable_verifier: None,
            max_frontier_slots: DEFAULT_MAX_FRONTIER_SLOTS,
            sticky_resume_enabled: false,
            hypothesis_branching_enabled: false,
            max_active_branches_per_group: DEFAULT_MAX_ACTIVE_BRANCHES_PER_GROUP,
            subagent_default_strategy: qioqio_tools::SubagentStrategy::StaticSearch,
            max_subagent_depth: DEFAULT_MAX_SUBAGENT_DEPTH,
            max_concurrent_child_subagents: DEFAULT_MAX_CONCURRENT_CHILD_SUBAGENTS,
            protected_nested_env_prefixes: Vec::new(),
        }
    }
}

impl OrchestratorRuntimeOptions {
    pub fn with_max_concurrent_workers(mut self, max: usize) -> Self {
        self.max_concurrent_workers = max.max(1);
        self
    }

    pub fn with_rate_limit_tracker(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limit_tracker = tracker;
        self
    }

    pub fn with_rate_limit_serialize_threshold(mut self, threshold: u32) -> Self {
        self.rate_limit_serialize_threshold = threshold;
        self
    }

    /// Sets default subagent wall-clock ceiling (`0` disables the default ceiling).
    pub fn with_default_hypothesis_timeout_secs(mut self, secs: u64) -> Self {
        self.default_hypothesis_timeout_secs = secs;
        self
    }

    /// Sets default subagent step cap (`0` disables the default cap).
    pub fn with_subagent_max_steps(mut self, max_steps: u32) -> Self {
        self.subagent_max_steps = if max_steps == 0 {
            0
        } else {
            max_steps.clamp(1, qioqio_tools::MAX_CONFIGURABLE_SUBAGENT_STEPS)
        };
        self
    }

    pub fn with_subagent_max_token_budget_pct(mut self, pct: u8) -> Self {
        self.subagent_max_token_budget_pct =
            pct.clamp(1, qioqio_tools::MAX_CONFIGURABLE_SUBAGENT_TOKEN_BUDGET_PCT);
        self
    }

    pub fn with_subagent_default_strategy(
        mut self,
        strategy: qioqio_tools::SubagentStrategy,
    ) -> Self {
        self.subagent_default_strategy = strategy;
        self
    }

    pub fn with_max_subagent_depth(mut self, depth: u8) -> Self {
        self.max_subagent_depth = depth.clamp(1, HARD_MAX_SUBAGENT_DEPTH);
        self
    }

    pub fn with_max_concurrent_child_subagents(mut self, max_children: usize) -> Self {
        self.max_concurrent_child_subagents =
            max_children.clamp(1, HARD_MAX_CONCURRENT_CHILD_SUBAGENTS);
        self
    }

    pub fn with_protected_nested_env_prefixes(mut self, prefixes: Vec<String>) -> Self {
        self.protected_nested_env_prefixes = prefixes
            .into_iter()
            .map(|p| p.trim().to_ascii_uppercase())
            .filter(|p| !p.is_empty())
            .collect();
        self
    }

    pub fn with_expose_spawn_subagent_tool(mut self, expose: bool) -> Self {
        self.expose_spawn_subagent_tool = expose;
        self
    }

    pub fn with_expose_subagent_budget_controls(mut self, expose: bool) -> Self {
        self.expose_subagent_budget_controls = expose;
        self
    }

    pub fn with_frontier_pump(mut self, enabled: bool) -> Self {
        self.enable_frontier_pump = enabled;
        self
    }

    pub fn with_frontier_pump_config(mut self, config: FrontierPumpConfig) -> Self {
        self.enable_frontier_pump = true;
        self.frontier_pump_config = config;
        self
    }

    pub fn with_slice_layout(mut self, layout: SliceLayoutConfig) -> Self {
        self.slice_layout = layout;
        self
    }

    pub fn with_focus_slice_chars(mut self, chars: Option<usize>) -> Self {
        self.focus_slice_chars = chars.filter(|&c| c > 0);
        self
    }

    pub fn with_effort_policy(mut self, policy: EffortPolicyConfig) -> Self {
        self.effort_policy = policy;
        self
    }

    pub fn with_reasoning_pacing(mut self, config: ReasoningPacingConfig) -> Self {
        self.reasoning_pacing = config;
        self
    }

    pub fn with_pacing_board(mut self, board: Arc<CampaignPacingBoard>) -> Self {
        self.pacing_board = Some(board);
        self
    }

    pub fn with_native_runtime(mut self, runtime: NativeSubagentRuntime) -> Self {
        self.native_runtime = Some(runtime);
        self
    }

    pub fn with_acp_delegate(mut self, delegate: Arc<dyn AcpSubagentDelegate>) -> Self {
        self.acp_delegate = Some(delegate);
        self
    }

    pub fn with_room_dispatcher(mut self, dispatcher: Arc<dyn RoomMemberDispatcher>) -> Self {
        self.room_dispatcher = Some(dispatcher);
        self
    }

    pub fn with_devils_advocate(mut self, verifier: Arc<dyn DevilsAdvocateVerifier>) -> Self {
        self.devils_advocate = Some(verifier);
        self
    }

    pub fn with_sandbox_provider(mut self, sandbox: Arc<dyn SandboxProvider>) -> Self {
        self.sandbox_provider = Some(sandbox);
        self
    }

    pub fn with_parent_session(mut self, session: Arc<dyn SessionState>) -> Self {
        self.parent_session = Some(session);
        self
    }

    pub fn with_blackboard_plugin(mut self, plugin: Arc<StateBlackboardPlugin>) -> Self {
        self.blackboard_plugin = Some(plugin);
        self
    }

    pub fn with_frontier_ledger(mut self, plugin: Arc<FrontierLedgerPlugin>) -> Self {
        self.frontier_ledger = Some(plugin);
        self
    }

    pub fn with_liveness_tracker(
        mut self,
        tracker: Arc<crate::state_bridge::LivenessTracker>,
    ) -> Self {
        self.liveness_tracker = Some(tracker);
        self
    }

    pub fn with_reasoning_prohibitions(mut self, prohibitions: Vec<String>) -> Self {
        self.reasoning_prohibitions = prohibitions;
        self
    }

    pub fn with_static_skill_guard(mut self, guard: Arc<StaticSkillCommandGuardPlugin>) -> Self {
        self.static_skill_guard = Some(guard);
        self
    }

    pub fn with_lease_manager(mut self, mgr: Arc<DetachedLeaseManager>) -> Self {
        self.lease_manager = Some(mgr);
        self
    }

    pub fn with_ctf_verifier_command(mut self, cmd: VerifierCommand) -> Self {
        self.ctf_verifier_command = Some(cmd);
        self
    }

    pub fn with_ctf_deliverable_verifier(
        mut self,
        verifier: Arc<dyn CtfDeliverableVerifier>,
    ) -> Self {
        self.ctf_deliverable_verifier = Some(verifier);
        self
    }

    pub fn with_max_frontier_slots(mut self, slots: usize) -> Self {
        self.max_frontier_slots = slots.max(1);
        self
    }

    pub fn with_sticky_resume_enabled(mut self, enabled: bool) -> Self {
        self.sticky_resume_enabled = enabled;
        self
    }

    pub fn with_hypothesis_branching_enabled(mut self, enabled: bool) -> Self {
        self.hypothesis_branching_enabled = enabled;
        self
    }

    pub fn with_max_active_branches_per_group(mut self, max: usize) -> Self {
        self.max_active_branches_per_group = max.clamp(1, DEFAULT_MAX_ACTIVE_BRANCHES_PER_GROUP);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TeamRosterPreset {
    DevSquad,
    AuditWolfpack,
    CtfStrike,
}

impl TeamRosterPreset {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DevSquad => "dev-squad",
            Self::AuditWolfpack => "audit-wolfpack",
            Self::CtfStrike => "ctf-strike",
        }
    }

    pub fn from_preset_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dev-squad" | "dev_squad" => Some(Self::DevSquad),
            "audit-wolfpack" | "audit_wolfpack" => Some(Self::AuditWolfpack),
            "ctf-strike" | "ctf_strike" => Some(Self::CtfStrike),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RosterExecutionRequest {
    pub preset: TeamRosterPreset,
    pub goal: String,
    #[serde(default)]
    pub target_files: Vec<String>,
    #[serde(default)]
    pub subtasks: Vec<SubtaskSpec>,
    #[serde(default)]
    pub hypothesis_timeout_secs: Option<u64>,
    #[serde(default)]
    pub ctf_verifier_command: Option<VerifierCommand>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RosterExecutionResult {
    pub preset: TeamRosterPreset,
    pub worker_outcomes: Vec<WorkerOutcomeRecord>,
    pub subagent_outcomes: Vec<SubagentOutcome>,
    pub final_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub falsification_report: Option<FalsificationReport>,
    #[serde(default)]
    pub surviving_findings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_deliverable: Option<DeliverableRecord>,
    pub short_circuited: bool,
    pub serialized_due_to_429: bool,
    pub total_usage: TokenUsage,
}

pub fn anonymize_text(raw: &str, extra_tokens: &[String]) -> String {
    let mut out = raw.to_owned();
    let mut tokens: Vec<String> = extra_tokens.to_vec();
    for builtin in [
        "claude",
        "anthropic",
        "openai",
        "codex",
        "gemini",
        "deepseek",
        "pi-agent",
        "pi-acp",
        "opencode",
    ] {
        tokens.push(builtin.to_owned());
    }
    tokens.sort_by_key(|t| std::cmp::Reverse(t.len()));
    tokens.dedup();
    for tok in tokens {
        if tok.trim().is_empty() {
            continue;
        }
        if let Ok(re) = Regex::new(&format!("(?i){}", regex::escape(&tok))) {
            out = re.replace_all(&out, "[REDACTED_IDENTITY]").into_owned();
        }
    }
    out
}

pub fn anonymize_debate_positions(
    positions: &[(String, String)],
    extra_tokens: &[String],
) -> Vec<(String, String)> {
    positions
        .iter()
        .enumerate()
        .map(|(idx, (_orig_label, text))| {
            (
                format!("Participant {}", idx + 1),
                anonymize_text(text, extra_tokens),
            )
        })
        .collect()
}
