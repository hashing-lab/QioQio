use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use qioqio_core::{
    CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream, ReasoningEffort,
};

/// Task phase for Reasoning Sandwich allocation (Plan high -> Execute medium/low -> Verify high).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPhase {
    Plan,
    Execute,
    Verify,
}

/// Configurable reasoning budget per task phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningSandwichConfig {
    pub plan_effort: ReasoningEffort,
    pub execute_effort: ReasoningEffort,
    pub verify_effort: ReasoningEffort,
}

impl Default for ReasoningSandwichConfig {
    fn default() -> Self {
        Self {
            plan_effort: ReasoningEffort::High,
            execute_effort: ReasoningEffort::Medium,
            verify_effort: ReasoningEffort::High,
        }
    }
}

impl ReasoningSandwichConfig {
    pub fn with_execute_effort(mut self, effort: ReasoningEffort) -> Self {
        self.execute_effort = effort;
        self
    }

    pub fn with_plan_effort(mut self, effort: ReasoningEffort) -> Self {
        self.plan_effort = effort;
        self
    }

    pub fn with_verify_effort(mut self, effort: ReasoningEffort) -> Self {
        self.verify_effort = effort;
        self
    }
}

/// Stateless helper implementing Reasoning Sandwich phase-to-effort mapping.
pub struct ReasoningSandwich;

impl ReasoningSandwich {
    pub fn effort_for(phase: ExecutionPhase, config: &ReasoningSandwichConfig) -> ReasoningEffort {
        match phase {
            ExecutionPhase::Plan => config.plan_effort,
            ExecutionPhase::Execute => config.execute_effort,
            ExecutionPhase::Verify => config.verify_effort,
        }
    }

    pub fn phase_from_role(role: &str) -> ExecutionPhase {
        match role.trim().to_ascii_lowercase().as_str() {
            "plan" | "planner" | "architect" => ExecutionPhase::Plan,
            "verify" | "verifier" | "review" | "reviewer" | "critic" => ExecutionPhase::Verify,
            _ => ExecutionPhase::Execute,
        }
    }

    /// Sets `request.reasoning_effort` if it is currently `None`.
    pub fn apply(
        request: &mut LlmRequest,
        phase: ExecutionPhase,
        config: &ReasoningSandwichConfig,
    ) {
        if request.reasoning_effort.is_none() {
            request.reasoning_effort = Some(Self::effort_for(phase, config));
        }
    }

    /// Unconditionally overrides `request.reasoning_effort` according to the phase.
    pub fn apply_force(
        request: &mut LlmRequest,
        phase: ExecutionPhase,
        config: &ReasoningSandwichConfig,
    ) {
        request.reasoning_effort = Some(Self::effort_for(phase, config));
    }
}

/// `LlmProvider` decorator applying Reasoning Sandwich effort for the active [`ExecutionPhase`].
pub struct ReasoningSandwichProvider {
    inner: Arc<dyn LlmProvider>,
    config: ReasoningSandwichConfig,
    phase: RwLock<ExecutionPhase>,
    override_explicit: bool,
}

impl ReasoningSandwichProvider {
    pub fn new(
        inner: Arc<dyn LlmProvider>,
        config: ReasoningSandwichConfig,
        initial_phase: ExecutionPhase,
    ) -> Self {
        Self {
            inner,
            config,
            phase: RwLock::new(initial_phase),
            override_explicit: false,
        }
    }

    pub fn from_provider<P: LlmProvider + 'static>(
        inner: P,
        config: ReasoningSandwichConfig,
        initial_phase: ExecutionPhase,
    ) -> Self {
        Self::new(Arc::new(inner), config, initial_phase)
    }

    pub fn with_override_explicit(mut self, override_explicit: bool) -> Self {
        self.override_explicit = override_explicit;
        self
    }

    pub fn set_phase(&self, phase: ExecutionPhase) {
        if let Ok(mut guard) = self.phase.write() {
            *guard = phase;
        }
    }

    pub fn phase(&self) -> ExecutionPhase {
        self.phase
            .read()
            .map(|guard| *guard)
            .unwrap_or(ExecutionPhase::Execute)
    }

    pub fn config(&self) -> &ReasoningSandwichConfig {
        &self.config
    }

    fn apply_phase(&self, request: &mut LlmRequest) {
        let phase = self.phase();
        if self.override_explicit {
            ReasoningSandwich::apply_force(request, phase, &self.config);
        } else {
            ReasoningSandwich::apply(request, phase, &self.config);
        }
    }
}

#[async_trait]
impl LlmProvider for ReasoningSandwichProvider {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }

    async fn complete(&self, mut request: LlmRequest) -> CoreResult<LlmResponse> {
        self.apply_phase(&mut request);
        self.inner.complete(request).await
    }

    async fn stream(&self, mut request: LlmRequest) -> CoreResult<LlmStream> {
        self.apply_phase(&mut request);
        self.inner.stream(request).await
    }
}
