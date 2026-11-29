use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use qioqio_core::{
    AgentExecutor, AgentId, AgentTask, BlackboardLayer, BlackboardOp, EventEnvelope, EventPayload,
    ExecutionContext, ExecutorKind, ExecutorRegistry, TaskId,
};
use tokio::sync::Mutex as AsyncMutex;

use super::super::types::{
    MultiAgentOrchestratorConfig, OrchestrationRequest, OrchestrationTopology, SubtaskSpec,
};

pub(crate) fn select_topology_for(
    executor_registry: &ExecutorRegistry,
    req: &OrchestrationRequest,
) -> OrchestrationTopology {
    if let Some(explicit) = req.topology {
        return match explicit {
            OrchestrationTopology::GroupDebate { max_rounds } => {
                OrchestrationTopology::GroupDebate {
                    max_rounds: max_rounds.clamp(1, 2),
                }
            }
            other => other,
        };
    }

    let eligible = executor_registry.list();
    if eligible.len() <= 1 {
        return OrchestrationTopology::Single;
    }

    if req.needs_debate
        || (req.verifiability < 0.4 && req.side_effect_risk >= 0.6 && eligible.len() >= 2)
    {
        return OrchestrationTopology::GroupDebate { max_rounds: 2 };
    }

    let bb_capable = executor_registry
        .list_by_capability(&qioqio_core::CapabilityFilter {
            requires_blackboard: Some(true),
            ..Default::default()
        })
        .len();

    if req.parallelizability >= 0.6 && req.write_coupling <= 0.4 && bb_capable >= 2 {
        return OrchestrationTopology::BlackboardSwarm;
    }

    if req.parallelizability >= 0.5 || req.subtasks.len() >= 2 {
        return OrchestrationTopology::OrchestratorWorker;
    }

    OrchestrationTopology::Single
}

pub(crate) fn select_executor_for(
    executor_registry: &ExecutorRegistry,
    spec: &SubtaskSpec,
    exclude_ids: &BTreeSet<String>,
) -> Option<Arc<dyn AgentExecutor>> {
    let mut filter = qioqio_core::CapabilityFilter::from(&spec.capability_filter);
    if filter.required_role.is_none() && !spec.role.is_empty() {
        filter.required_role = Some(spec.role.clone());
    }

    let mut candidates = executor_registry.list_by_capability(&filter);
    if candidates.is_empty() && filter.required_role.is_some() {
        filter.required_role = None;
        candidates = executor_registry.list_by_capability(&filter);
    }

    if let Some(kind_tag) = spec.preferred_kind {
        let kind_matches: Vec<Arc<dyn AgentExecutor>> = candidates
            .iter()
            .filter(|e| e.kind().tag() == kind_tag)
            .cloned()
            .collect();
        if !kind_matches.is_empty() {
            if let Some(fresh) = kind_matches
                .iter()
                .find(|e| !exclude_ids.contains(e.id()))
            {
                return Some(Arc::clone(fresh));
            }
            return kind_matches.into_iter().next();
        }
        let by_kind = executor_registry.list_by_kind(kind_tag);
        if let Some(fresh) = by_kind.iter().find(|e| !exclude_ids.contains(e.id())) {
            return Some(Arc::clone(fresh));
        }
        if let Some(first) = by_kind.into_iter().next() {
            return Some(first);
        }
    }

    if let Some(fresh) = candidates.iter().find(|e| !exclude_ids.contains(e.id())) {
        return Some(Arc::clone(fresh));
    }
    candidates
        .into_iter()
        .next()
        .or_else(|| executor_registry.list().into_iter().next())
}

pub(crate) async fn emit_bb_event(
    event_emit_lock: &AsyncMutex<()>,
    ctx: &ExecutionContext,
    op: BlackboardOp,
    key: String,
    layer: BlackboardLayer,
    author: AgentId,
) {
    let _guard = event_emit_lock.lock().await;
    let _ = ctx
        .session
        .append_event(EventEnvelope::new(
            None,
            author.clone(),
            ExecutorKind::Native,
            EventPayload::BlackboardMutation {
                op,
                key,
                layer,
                author,
            },
        ))
        .await;
}

pub(crate) fn make_task(
    config: &MultiAgentOrchestratorConfig,
    prompt: String,
    role: String,
) -> AgentTask {
    AgentTask {
        task_id: TaskId::new(),
        prompt,
        role,
        static_system_prefix: config.default_static_prefix.clone(),
        model: config.default_model.clone(),
        budget: config.default_budget,
        metadata: BTreeMap::new(),
    }
}
