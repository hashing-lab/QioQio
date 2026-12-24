//! `M17` (`m17_radix_control`): Cybernetic Radix Control + Active SLAM plugin.
//!
//! - Zero manual frontier tools (`tools() -> vec![]`); Layer-1 `0ms` passive extraction in
//!   `wrap_tool_call` + incremental `$QIOQIO_FRONTIER_SINK` JSONL ingestion.
//! - Layer-2 async non-blocking short-window non-reasoning semantic mapper.
//! - Anti-distortion conditional observations `(surface, identity, condition) -> outcome` with
//!   automatic reopening of prior `AccessDenied` (`401/403`) surfaces upon new identity discovery.
//! - Strict KV-cache preservation: `before_model` is 100% silent during normal progress;
//!   append-only compact tail nudges (`<= 1,500` chars) only on stagnation, Stage 2, or
//!   arrival of async `glm-5.3` strategic advisor hypotheses.

pub mod advisor;
pub mod controller;
pub mod cyber_extractor;
pub mod observer;
pub mod semantic_mapper;
pub mod state;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CoreResult, Durability, HarnessPlugin, HookDecision,
    LlmProvider, ModelHookContext, PluginContext, PluginMetadata, StopContext, Tool, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state_bridge::{
    DigestAnchorProvider, FactRecallProvider, MAX_DIGEST_ANCHOR_CHARS, clip_digest_anchor,
};

pub use observer::{ExtractorMode, now_epoch_ms};
pub use state::{
    AdvisorHypothesis, ConditionDim, FrontierEntry, FrontierStatus, IdentityScope, OutcomeClass,
    ProgressTelemetry, RADIX_STATE_SCHEMA_VERSION, RadixHudSnapshot, RadixSharedState, RadixStage,
    RadixState, ScopedObservation, SurfaceKey,
};

pub const PLUGIN_ID: &str = "m17_radix_control";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RadixControlConfig {
    pub extractor_mode: ExtractorMode,
    pub state_path: Option<PathBuf>,
    pub sink_path: Option<PathBuf>,
    pub target_goals: usize,
    pub initial_verified_goals: usize,
    pub mapper_enabled: bool,
    pub mapper_min_elapsed_secs: u64,
    pub mapper_min_steps: usize,
    pub mapper_interval_steps: usize,
    pub mapper_max_input_chars: usize,
    pub stagnation_steps_nudge: usize,
    pub stage2_trigger_secs_single: u64,
    pub stage2_trigger_secs_multi: u64,
    pub yield_stagnation_secs_single: u64,
    pub yield_stagnation_secs_multi: u64,
    pub advisor_cooldown_secs: u64,
    pub max_advisor_calls_per_stage: u32,
    pub max_stop_retries: usize,
    pub max_nudge_chars: usize,
    pub is_subagent: bool,
}

impl Default for RadixControlConfig {
    fn default() -> Self {
        Self {
            extractor_mode: ExtractorMode::Generic,
            state_path: None,
            sink_path: None,
            target_goals: 1,
            initial_verified_goals: 0,
            mapper_enabled: true,
            mapper_min_elapsed_secs: 60,
            mapper_min_steps: 10,
            mapper_interval_steps: 6,
            mapper_max_input_chars: 12_000,
            stagnation_steps_nudge: 5,
            stage2_trigger_secs_single: 240,
            stage2_trigger_secs_multi: 360,
            yield_stagnation_secs_single: 660,
            yield_stagnation_secs_multi: 1140,
            advisor_cooldown_secs: 240,
            max_advisor_calls_per_stage: 2,
            max_stop_retries: 3,
            max_nudge_chars: 1_500,
            is_subagent: false,
        }
    }
}

pub struct RadixControlPlugin {
    metadata: PluginMetadata,
    config: RadixControlConfig,
    shared: Arc<RadixSharedState>,
    mapper_llm: Option<Arc<dyn LlmProvider>>,
    mapper_model: Option<String>,
    advisor_llm: Option<Arc<dyn LlmProvider>>,
    advisor_model: Option<String>,
    fact_recall: Option<Arc<dyn FactRecallProvider>>,
    sink_cursors: Arc<StdMutex<HashMap<PathBuf, u64>>>,
}

impl RadixControlPlugin {
    pub fn new(config: RadixControlConfig) -> Self {
        let initial_state = RadixState::new(
            now_epoch_ms(),
            config.target_goals,
            config.initial_verified_goals,
        );
        let state_path = config.state_path.clone();
        Self {
            metadata: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "Radix Control & Active SLAM".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                durability: Durability::Capability,
                description: "Zero-ceremony passive observation, conditional identity reopening, KV-cache-preserving tail nudging, async strategic advisor, and Active SLAM stop gate.".to_owned(),
            },
            config,
            shared: Arc::new(RadixSharedState::new(initial_state, state_path)),
            mapper_llm: None,
            mapper_model: None,
            advisor_llm: None,
            advisor_model: None,
            fact_recall: None,
            sink_cursors: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn with_fact_recall(mut self, provider: Arc<dyn FactRecallProvider>) -> Self {
        self.fact_recall = Some(provider);
        self
    }

    pub fn has_fact_recall(&self) -> bool {
        self.fact_recall.is_some()
    }

    pub fn with_mapper_llm(
        mut self,
        provider: Arc<dyn LlmProvider>,
        model: impl Into<String>,
    ) -> Self {
        self.mapper_llm = Some(provider);
        self.mapper_model = Some(model.into());
        self
    }

    pub fn with_advisor_llm(
        mut self,
        provider: Arc<dyn LlmProvider>,
        model: impl Into<String>,
    ) -> Self {
        self.advisor_llm = Some(provider);
        self.advisor_model = Some(model.into());
        self
    }

    /// Creates a subagent handle sharing the parent's live `Arc<RadixSharedState>` and
    /// `$QIOQIO_FRONTIER_SINK` cursor, while disabling leaf advisor spawning and stop gating.
    pub fn clone_for_subagent(&self) -> Self {
        let mut cfg = self.config.clone();
        cfg.is_subagent = true;
        Self {
            metadata: self.metadata.clone(),
            config: cfg,
            shared: Arc::clone(&self.shared),
            mapper_llm: self.mapper_llm.clone(),
            mapper_model: self.mapper_model.clone(),
            advisor_llm: None,
            advisor_model: None,
            fact_recall: None,
            sink_cursors: Arc::clone(&self.sink_cursors),
        }
    }

    pub fn config(&self) -> &RadixControlConfig {
        &self.config
    }

    pub fn shared_state(&self) -> Arc<RadixSharedState> {
        Arc::clone(&self.shared)
    }

    pub fn hud_snapshot(&self) -> RadixHudSnapshot {
        self.shared.hud_snapshot()
    }

    fn resolve_state_path(&self, ctx: &PluginContext, start_env: &BTreeMap<String, String>) -> PathBuf {
        if let Some(val) = start_env
            .get("QIOQIO_RADIX_STATE_PATH")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return PathBuf::from(val);
        }
        if let Some(p) = self
            .config
            .state_path
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            return p.clone();
        }
        if let Some(val) = std::env::var_os("QIOQIO_RADIX_STATE_PATH").filter(|v| !v.is_empty()) {
            return PathBuf::from(val);
        }
        ctx.workspace_root.join(".qioqio").join("radix_state.json")
    }
}

fn parse_env_usize(env: &BTreeMap<String, String>, key: &str) -> Option<usize> {
    env.get(key)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .or_else(|| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
}

fn parse_env_u32(env: &BTreeMap<String, String>, key: &str) -> Option<u32> {
    env.get(key)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .or_else(|| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
        })
}

fn parse_env_string(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        })
}

fn parse_primary_hosts_env(env: &BTreeMap<String, String>) -> Vec<String> {
    parse_env_string(env, "QIOQIO_RADIX_PRIMARY_HOSTS")
        .map(|raw| {
            raw.split([',', ';', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_metadata_usize(meta: &BTreeMap<String, Value>, key: &str) -> Option<usize> {
    meta.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
}

#[async_trait]
impl HarnessPlugin for RadixControlPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.metadata
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        Vec::new()
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if self.config.is_subagent {
            return Ok(HookDecision::Continue);
        }

        let state_path = self.resolve_state_path(ctx, &start.env);
        self.shared.set_state_path(state_path.clone());

        let target_goals = parse_env_usize(&start.env, "QIOQIO_RADIX_TARGET_GOALS")
            .or_else(|| parse_metadata_usize(&start.metadata, "target_flags"))
            .or_else(|| parse_metadata_usize(&ctx.metadata, "target_flags"))
            .unwrap_or(self.config.target_goals);
        let initial_verified = parse_env_usize(&start.env, "QIOQIO_RADIX_INITIAL_VERIFIED_GOALS")
            .unwrap_or(self.config.initial_verified_goals);
        let env_requeue = parse_env_u32(&start.env, "QIOQIO_RADIX_REQUEUE_COUNT");
        let primary_hosts = parse_primary_hosts_env(&start.env);
        let env_epoch = parse_env_string(&start.env, "QIOQIO_RADIX_ENV_EPOCH")
            .or_else(|| parse_env_string(&start.env, "QIOQIO_ENV_EPOCH"));
        let now_ms = self.shared.now_ms();

        let loaded = match RadixState::load_if_exists(&state_path) {
            Ok(opt) => opt,
            Err(err) => {
                tracing::warn!(path = %state_path.display(), error = %err, "ignoring corrupted radix_state.json");
                None
            }
        };

        let trigger_requeue_advisor = self.shared.write_state(|state| {
            if let Some(prev) = loaded {
                let restarted_prior = prev.telemetry.total_steps > 0;
                let prev_env_epoch = prev.telemetry.last_env_epoch.clone();
                *state = prev;
                if let Some(rq) = env_requeue {
                    state.telemetry.requeue_count = state.telemetry.requeue_count.max(rq);
                } else if restarted_prior {
                    state.telemetry.requeue_count = state.telemetry.requeue_count.saturating_add(1);
                }
                let same_env_epoch = env_epoch.is_some() && prev_env_epoch == env_epoch;
                let env_epoch_changed =
                    env_epoch.is_some() && prev_env_epoch.is_some() && prev_env_epoch != env_epoch;
                if env_epoch_changed || (restarted_prior && !same_env_epoch) {
                    state.mark_ephemeral_identities_stale();
                }
                // Always reset per-container session clock & stage when resuming from disk
                // (even when `requeue_count == 0`, e.g. container_dead / llm_outage / timeout).
                state.telemetry.stage = RadixStage::Stage1Fast;
                state.telemetry.stage2_entered_ms = None;
                state.telemetry.advisor_absorbed_ms = None;
                state.telemetry.advisor_invocations = 0;
                state.telemetry.last_advisor_call_ms = None;
                state.telemetry.stagnation_steps = 0;
                state.telemetry.stagnation_secs = 0;
                state.telemetry.consecutive_goal_rejections = 0;
                state.telemetry.consecutive_transient_errors = 0;
                state.telemetry.last_progress_ms = now_ms;
                state.telemetry.started_at_ms = now_ms;
                state.telemetry.yield_requested = false;
            } else if let Some(rq) = env_requeue {
                state.telemetry.requeue_count = state.telemetry.requeue_count.max(rq);
            }

            state.set_primary_hosts(primary_hosts);
            if env_epoch.is_some() {
                state.telemetry.last_env_epoch = env_epoch;
            }

            if target_goals > 0 {
                state.telemetry.target_goals = target_goals;
            }
            state.telemetry.verified_goals =
                state.telemetry.verified_goals.max(initial_verified);
            state.recompute_frontier_counts();
            state.telemetry.requeue_count >= 1
        });

        self.shared
            .cancelled
            .store(false, std::sync::atomic::Ordering::Release);
        self.shared.clear_platform_hint_state();
        self.shared.reset_alert_streaks();
        self.shared.reset_recall_state();
        self.shared
            .advisor_terminal_no_items
            .store(false, std::sync::atomic::Ordering::Release);
        self.shared
            .stage2_notice_pending
            .store(false, std::sync::atomic::Ordering::Release);
        self.shared
            .last_nudged_stagnation_step
            .store(0, std::sync::atomic::Ordering::Release);

        self.shared.persist();

        if trigger_requeue_advisor {
            advisor::maybe_spawn_advisor(
                &self.config,
                &self.shared,
                self.advisor_llm.as_ref(),
                self.advisor_model.as_deref(),
                true,
            );
        }

        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        controller::handle_before_model(
            &self.config,
            &self.shared,
            self.advisor_llm.as_ref(),
            self.advisor_model.as_deref(),
            self.fact_recall.as_ref(),
            ctx,
            model_ctx,
        )
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let output = next.call(call.clone()).await?;
        observer::observe_tool_call(
            &self.shared,
            &self.sink_cursors,
            self.config.extractor_mode,
            self.config.sink_path.as_ref(),
            self.config.is_subagent,
            tool_ctx,
            &call,
            &output,
        );
        semantic_mapper::maybe_spawn_mapper(
            &self.config,
            &self.shared,
            self.mapper_llm.as_ref(),
            self.mapper_model.as_deref(),
        );
        Ok(output)
    }

    async fn on_stop(
        &self,
        ctx: &PluginContext,
        stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        controller::handle_on_stop(&self.config, &self.shared, ctx, stop_ctx).await
    }

    async fn after_agent(
        &self,
        _ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        if !self.config.is_subagent {
            self.shared
                .cancelled
                .store(true, std::sync::atomic::Ordering::Release);
            self.shared.persist();
        }
        Ok(())
    }
}

#[async_trait]
impl DigestAnchorProvider for RadixControlPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    async fn render_digest_anchor(&self, _ctx: &PluginContext) -> CoreResult<Option<String>> {
        let rendered = self.shared.read_state(|s| {
            if s.telemetry.total_steps == 0
                && s.frontier.is_empty()
                && s.identities.len() <= 1
                && s.verified_assets.is_empty()
            {
                return None;
            }
            let ids: Vec<&str> = s
                .identities
                .iter()
                .filter(|i| !i.stale)
                .map(|i| i.id.as_str())
                .collect();
            let mut out = format!(
                "[Radix M17 Anchor] stage={}, epoch={}, goals={}/{}, identities=[{}]",
                s.telemetry.stage.as_str(),
                s.telemetry.progress_epoch,
                s.telemetry.verified_goals,
                s.telemetry.target_goals,
                ids.join(", "),
            );
            let open = s.prioritized_open_frontier(6);
            if !open.is_empty() {
                out.push_str("\nOpen/Reopened frontier:");
                for entry in open {
                    let tag = if entry.status == FrontierStatus::Reopened {
                        "REOPENED"
                    } else {
                        "open"
                    };
                    let _ = write!(out, "\n- [{tag} p={}] {} [{}]", entry.priority, entry.surface, entry.condition);
                }
            }
            if !s.verified_assets.is_empty() {
                let tail: Vec<&str> = s
                    .verified_assets
                    .iter()
                    .rev()
                    .take(4)
                    .map(String::as_str)
                    .collect();
                let _ = write!(out, "\nVerified assets: {}", tail.join(", "));
            }
            Some(clip_digest_anchor(&out, MAX_DIGEST_ANCHOR_CHARS))
        });
        Ok(rendered)
    }
}
