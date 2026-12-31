use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use qioqio_core::{
    DefaultSessionState, EventEnvelope, EventId, EventLog, EventPayload, ExecutorKind,
    ExecutorRegistry, JsonlTreeEventLog, SessionId, SessionOwnerInfo, SessionState, TokenUsage,
};
use qioqio_profiles::{CliOverrides, RecommendInput, TaskRecommender};
use serde_json::{Value, json};

use crate::commands::{AgentsArgs, RecommendArgs, RecommendMode, ReplayArgs, TreeArgs};
use crate::mock_script::ScriptedMockLlm;
use super::assembly::assemble_plugins_and_tools;
use super::llm::build_llm_for_role;
use super::profile::{
    apply_env_profile_defaults, is_offline_env, load_effective_profile,
    load_effective_profile_5layer, resolve_profiles_dir,
};

pub async fn exec_recommend(args: RecommendArgs) -> Result<Value> {
    let input = RecommendInput::new(&args.task);
    let rec = match args.mode {
        RecommendMode::Deterministic => TaskRecommender::recommend_deterministic(&input),
        RecommendMode::Llm => {
            let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
            let model_name = args.model_profile.as_deref().unwrap_or("claude");
            let profile =
                load_effective_profile(&profiles_dir, Some(model_name), None, &[], None)?;
            let classifier_model = profile
                .model
                .classifier_model
                .clone()
                .unwrap_or_else(|| profile.model.default_model.clone());
            let mock = match &args.mock_script {
                Some(path) => Some(ScriptedMockLlm::from_file(path)?),
                None => None,
            };
            let provider = build_llm_for_role(&profile, "classifier", mock.as_ref())?;
            TaskRecommender::recommend_with_llm(&input, provider, &classifier_model).await
        }
    };
    Ok(serde_json::to_value(rec)?)
}

fn event_payload_type_name(payload: &EventPayload) -> &'static str {
    match payload {
        EventPayload::UserInput { .. } => "user_input",
        EventPayload::SteeringInject { .. } => "steering_inject",
        EventPayload::ModelRequest { .. } => "model_request",
        EventPayload::ModelResponse { .. } => "model_response",
        EventPayload::ToolCall { .. } => "tool_call",
        EventPayload::ToolResult { .. } => "tool_result",
        EventPayload::HookDecision { .. } => "hook_decision",
        EventPayload::ExternalAgentOutput { .. } => "external_agent_output",
        EventPayload::BlackboardMutation { .. } => "blackboard_mutation",
        EventPayload::CompactionCheckpoint { .. } => "compaction_checkpoint",
        EventPayload::VerificationResult { .. } => "verification_result",
    }
}

pub(crate) fn compute_replay_stats(events: &[EventEnvelope]) -> Value {
    let mut event_type_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tool_calls: usize = 0;
    let mut tool_results: usize = 0;
    let mut tool_duration_ms_total: u64 = 0;
    let mut usage = TokenUsage::default();
    // Pending final ACP usage per agent_id; cleared if the same ACP turn immediately
    // commits a verified `ModelResponse` carrying the same turn's usage (prevents 2x count).
    let mut pending_acp_usage: BTreeMap<String, TokenUsage> = BTreeMap::new();

    for ev in events {
        let type_name = event_payload_type_name(&ev.payload);
        *event_type_counts.entry(type_name.to_owned()).or_insert(0) += 1;

        match &ev.payload {
            EventPayload::ToolCall { .. } => {
                tool_calls = tool_calls.saturating_add(1);
            }
            EventPayload::ToolResult { duration_ms, .. } => {
                tool_results = tool_results.saturating_add(1);
                tool_duration_ms_total = tool_duration_ms_total.saturating_add(*duration_ms);
            }
            EventPayload::ModelResponse { usage: resp_usage, .. } => {
                if matches!(ev.executor_kind, qioqio_core::ExecutorKind::Acp { .. }) {
                    pending_acp_usage.remove(ev.agent_id.as_str());
                }
                usage.accumulate(resp_usage);
            }
            // ACP agents report final usage via ExternalAgentOutput on the "usage" stream
            // (JSON-serialized TokenUsage); stash per agent so a subsequent verified
            // ModelResponse on the same turn replaces it instead of double-counting.
            EventPayload::ExternalAgentOutput {
                stream,
                content,
                is_final: true,
                ..
            } if stream == "usage" => {
                if let Ok(agent_usage) = serde_json::from_str::<TokenUsage>(content)
                    && let Some(prev) =
                        pending_acp_usage.insert(ev.agent_id.as_str().to_owned(), agent_usage)
                {
                    usage.accumulate(&prev);
                }
            }
            _ => {}
        }
    }

    for leftover in pending_acp_usage.values() {
        usage.accumulate(leftover);
    }

    let cache_hit_rate = if usage.input_tokens == 0 {
        0.0
    } else {
        usage.cached_tokens as f64 / usage.input_tokens as f64
    };

    json!({
        "total_events": events.len(),
        "event_type_counts": event_type_counts,
        "tool_calls": tool_calls,
        "tool_results": tool_results,
        "tool_duration_ms_total": tool_duration_ms_total,
        "usage": {
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "cached_tokens": usage.cached_tokens,
            "cache_creation_tokens": usage.cache_creation_tokens,
            "reasoning_tokens": usage.reasoning_tokens,
        },
        "cache_hit_rate": cache_hit_rate,
    })
}

pub fn format_replay_stats_text(val: &Value) -> String {
    let head = val
        .get("head")
        .and_then(Value::as_str)
        .unwrap_or("<none>");
    let stats = val.get("stats");
    let total_events = stats
        .and_then(|s| s.get("total_events"))
        .and_then(Value::as_u64)
        .or_else(|| val.get("count").and_then(Value::as_u64))
        .unwrap_or(0);
    let tool_calls = stats
        .and_then(|s| s.get("tool_calls"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let tool_results = stats
        .and_then(|s| s.get("tool_results"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let tool_duration_ms_total = stats
        .and_then(|s| s.get("tool_duration_ms_total"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let usage = stats.and_then(|s| s.get("usage"));
    let input_tokens = usage
        .and_then(|u| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_tokens = usage
        .and_then(|u| u.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_creation_tokens = usage
        .and_then(|u| u.get("cache_creation_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = usage
        .and_then(|u| u.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_hit_rate = stats
        .and_then(|s| s.get("cache_hit_rate"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let type_summary = stats
        .and_then(|s| s.get("event_type_counts"))
        .and_then(Value::as_object)
        .map(|map| {
            if map.is_empty() {
                "none".to_owned()
            } else {
                map.iter()
                    .map(|(k, v)| format!("{k}={}", v.as_u64().unwrap_or(0)))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        })
        .unwrap_or_else(|| "none".to_owned());

    format!(
        "Replay stats (head={head}):\n  total_events: {total_events}\n  event_types: {type_summary}\n  tools: calls={tool_calls}, results={tool_results}, duration_ms_total={tool_duration_ms_total}\n  tokens: input={input_tokens}, output={output_tokens}, cached={cached_tokens}, cache_creation={cache_creation_tokens}, reasoning={reasoning_tokens}\n  cache_hit_rate: {:.2}% ({cache_hit_rate:.4})",
        cache_hit_rate * 100.0
    )
}

pub async fn exec_replay(args: ReplayArgs) -> Result<Value> {
    if !args.log.is_file() {
        bail!("event log '{}' does not exist", args.log.display());
    }
    let log = JsonlTreeEventLog::open_read_only(&args.log)?;
    let all = log.all_events().await?;
    // Validate parent_id referential integrity across all records (fail closed on dangling parent_id)
    let id_set: BTreeSet<&str> = all.iter().map(|e| e.id.as_str()).collect();
    for ev in &all {
        if let Some(pid) = &ev.parent_id
            && !id_set.contains(pid.as_str())
        {
            bail!(
                "corrupt event log '{}': event '{}' references dangling parent_id '{}'",
                args.log.display(),
                ev.id,
                pid
            );
        }
    }

    let (head_used, events) = if let Some(head_str) = &args.head {
        let target = EventId::from_string(head_str.clone());
        let chain = log.lineage(&target).await?;
        (Some(head_str.clone()), chain)
    } else {
        let head = log.head().await?;
        let head_str = head.as_ref().map(|h| h.as_str().to_owned());
        let events = if args.stats
            && let Some(head_id) = head.as_ref()
        {
            log.lineage(head_id).await?
        } else {
            all
        };
        (head_str, events)
    };

    if args.stats {
        let stats = compute_replay_stats(&events);
        Ok(json!({
            "log": args.log.display().to_string(),
            "head": head_used,
            "count": events.len(),
            "events": events,
            "stats": stats,
        }))
    } else {
        Ok(json!({
            "log": args.log.display().to_string(),
            "head": head_used,
            "count": events.len(),
            "events": events,
        }))
    }
}

/// Sentinel rollback target recognized by `tree --rollback` and Remote-SSH `RewindSession`
/// to move `.head` to `None` (empty session before Turn 1).
pub const SESSION_START_ROLLBACK_TARGET: &str = "__session_start__";

pub async fn exec_tree(args: TreeArgs) -> Result<Value> {
    if !args.log.is_file() {
        bail!("event log '{}' does not exist", args.log.display());
    }
    let log = if args.rollback.is_some() {
        JsonlTreeEventLog::open_exclusive(
            &args.log,
            SessionOwnerInfo::current("cli-tree-rollback", None),
        )?
    } else {
        JsonlTreeEventLog::open_read_only(&args.log)?
    };
    if let Some(target_str) = &args.rollback {
        if target_str.trim() == SESSION_START_ROLLBACK_TARGET {
            log.set_head(None).await?;
        } else {
            let all = log.all_events().await?;
            let active_lineage = match log.head().await? {
                Some(hid) => log.lineage(&hid).await?,
                None => Vec::new(),
            };
            let target = crate::interactive::history::resolve_checkpoint_target(
                &all,
                &active_lineage,
                target_str,
            )
            .with_context(|| {
                format!(
                    "cannot rollback '{}' to '{target_str}'",
                    args.log.display()
                )
            })?;
            log.set_head(Some(target)).await?;
        }
    }

    let head_id = log.head().await?;
    let head = head_id.as_ref().map(|h| h.as_str().to_owned());
    let all = log.all_events().await?;
    let mut out = json!({
        "log": args.log.display().to_string(),
        "head": head,
        "total_events": all.len(),
    });
    if args.steps {
        let lineage = match &head_id {
            Some(hid) => log.lineage(hid).await?,
            None => Vec::new(),
        };
        let checkpoints = crate::interactive::history::list_step_checkpoints(&lineage);
        out["checkpoints"] = serde_json::to_value(checkpoints)?;
    }
    Ok(out)
}

pub async fn exec_agents(args: AgentsArgs) -> Result<Value> {
    let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
    let overrides = CliOverrides {
        disable_scaffolds: args.disable_scaffolds.then_some(true),
        ..CliOverrides::default()
    };
    let (loaded, has_overlays) = load_effective_profile_5layer(
        &profiles_dir,
        Path::new("."),
        args.model_profile.as_deref(),
        Some(&args.profile),
        &args.profile_overlays,
        Some(&overrides),
    )?;
    let mut profile = loaded.profile;
    apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        false,
        false,
        false,
        is_offline_env(),
    )?;

    let mut executors = Vec::new();
    if profile.roles.is_empty() {
        executors.push(json!({
            "role": profile.scenario.default_role,
            "id": format!("native-{}", profile.scenario.default_role),
            "kind": "native",
            "model": profile.model.default_model,
        }));
    } else {
        for (role_name, binding) in &profile.roles {
            let exec_kind = binding.to_executor_kind(&profile.acp_templates)?;
            let kind_str = match exec_kind {
                ExecutorKind::Native => "native",
                ExecutorKind::Acp { .. } => "acp",
                ExecutorKind::GenericCli { .. } => "generic_cli",
            };
            let resolved = binding.resolve_acp(&profile.acp_templates)?;
            executors.push(json!({
                "role": role_name,
                "id": format!("{kind_str}-{role_name}"),
                "kind": kind_str,
                "executor_kind": exec_kind,
                "model": binding.model.clone().unwrap_or_else(|| profile.model.default_model.clone()),
                "acp_command": resolved.acp_command,
                "acp_args": resolved.acp_args,
                "acp_permission_policy": (kind_str == "acp").then(|| resolved.effective_acp_permission_policy()),
                "mcp_injection_mode": (kind_str == "acp").then(|| resolved.effective_mcp_injection_mode()),
                "cli_command": binding.cli_command,
            }));
        }
    }

    let dummy_log: Arc<dyn EventLog> = Arc::new(qioqio_core::InMemoryEventLog::new());
    let dummy_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        dummy_log,
        profile.safety.budget.to_budget_limits(),
        Vec::new(),
    ));
    let (pm, tool_reg) = assemble_plugins_and_tools(
        &profile,
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        dummy_session,
        Arc::new(qioqio_core::InMemoryBlackboardStore::new()),
        None,
        None,
        Arc::new(ExecutorRegistry::new()),
        None,
        None,
        Vec::new(),
        Arc::new(qioqio_plugins::m10_safety_guard::FailClosedHitlApprover),
        true,
        true,
        None,
    )?;

    let plugins: Vec<Value> = pm
        .list()
        .into_iter()
        .filter(|m| m.id != "cli_runtime_policy")
        .map(|m| serde_json::to_value(m).unwrap_or_else(|_| json!({})))
        .collect();

    let tools: Vec<Value> = tool_reg
        .read()
        .map_err(|_| anyhow!("shared tool registry lock poisoned"))?
        .all_specs()
        .into_iter()
        .map(|s| {
            json!({
                "name": s.name,
                "read_only": s.read_only,
                "deferred": s.deferred,
                "tags": s.tags,
            })
        })
        .collect();

    Ok(json!({
        "profile_name": profile.profile_name,
        "scenario": profile.scenario,
        "sandbox": profile.sandbox,
        "executors": executors,
        "plugins": plugins,
        "tools": tools,
    }))
}
