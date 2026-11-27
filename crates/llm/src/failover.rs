use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::Instant;

use qioqio_core::{CoreError, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream};

/// One candidate entry in [`FailoverProviderPool`].
#[derive(Clone)]
pub struct FailoverTarget {
    pub provider: Arc<dyn LlmProvider>,
    pub model_override: Option<String>,
}

impl FailoverTarget {
    pub fn new(provider: Arc<dyn LlmProvider>) -> Self {
        Self {
            provider,
            model_override: None,
        }
    }

    pub fn with_model_override(mut self, model: impl Into<String>) -> Self {
        self.model_override = Some(model.into());
        self
    }
}

/// Configuration for [`FailoverProviderPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FailoverConfig {
    pub cooldown: Duration,
    pub fail_over_on_all_model_errors: bool,
}

impl Default for FailoverConfig {
    fn default() -> Self {
        Self {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        }
    }
}

/// Classifies whether an error represents a transient provider/transport failure eligible
/// for failover and cooldown.
pub fn is_transient_error(err: &CoreError) -> bool {
    match err {
        CoreError::Cancelled
        | CoreError::BudgetExceeded(_)
        | CoreError::SafetyViolation(_)
        | CoreError::HookBlocked { .. }
        | CoreError::InvalidState(_) => false,
        CoreError::Io(_) => true,
        CoreError::Model(msg) => {
            if msg.contains("[permanent:") {
                return false;
            }
            if msg.contains("[transient:") {
                return true;
            }
            let lower = msg.to_ascii_lowercase();
            lower.contains("429")
                || lower.contains("rate limit")
                || lower.contains("too many requests")
                || lower.contains("timeout")
                || lower.contains("timed out")
                || lower.contains("502")
                || lower.contains("503")
                || lower.contains("504")
                || lower.contains("500")
                || lower.contains("connection")
                || lower.contains("temporarily unavailable")
        }
        _ => false,
    }
}

fn is_control_or_non_model_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Cancelled
            | CoreError::BudgetExceeded(_)
            | CoreError::SafetyViolation(_)
            | CoreError::HookBlocked { .. }
            | CoreError::InvalidState(_)
    )
}

/// Priority-ordered multi-provider failover pool with per-provider cooldown tracking
/// and automatic recovery once cooldown expires.
pub struct FailoverProviderPool {
    pool_id: String,
    targets: Vec<FailoverTarget>,
    config: FailoverConfig,
    cooldown_until: Mutex<Vec<Option<Instant>>>,
}

impl FailoverProviderPool {
    pub fn new(
        pool_id: impl Into<String>,
        targets: Vec<FailoverTarget>,
        config: FailoverConfig,
    ) -> CoreResult<Self> {
        if targets.is_empty() {
            return Err(CoreError::InvalidState(
                "FailoverProviderPool requires at least one target".to_owned(),
            ));
        }
        let len = targets.len();
        Ok(Self {
            pool_id: pool_id.into(),
            targets,
            config,
            cooldown_until: Mutex::new(vec![None; len]),
        })
    }

    pub fn from_providers(
        pool_id: impl Into<String>,
        providers: Vec<Arc<dyn LlmProvider>>,
        config: FailoverConfig,
    ) -> CoreResult<Self> {
        let targets = providers.into_iter().map(FailoverTarget::new).collect();
        Self::new(pool_id, targets, config)
    }

    pub fn config(&self) -> FailoverConfig {
        self.config
    }

    pub fn targets(&self) -> &[FailoverTarget] {
        &self.targets
    }

    pub fn is_in_cooldown(&self, index: usize) -> bool {
        let now = Instant::now();
        self.cooldown_until
            .lock()
            .ok()
            .and_then(|guard| guard.get(index).copied().flatten())
            .is_some_and(|until| now < until)
    }

    fn candidate_indices(&self) -> CoreResult<Vec<usize>> {
        let now = Instant::now();
        let mut guard = self.cooldown_until.lock().map_err(|_| {
            CoreError::InvalidState("failover cooldown mutex poisoned".to_owned())
        })?;
        let mut candidates = Vec::with_capacity(self.targets.len());
        for (idx, slot) in guard.iter_mut().enumerate() {
            match *slot {
                Some(until) if now < until => {}
                Some(_) => {
                    *slot = None;
                    candidates.push(idx);
                }
                None => candidates.push(idx),
            }
        }
        Ok(candidates)
    }

    fn mark_cooldown(&self, idx: usize) {
        if self.config.cooldown.is_zero() {
            return;
        }
        if let Ok(mut guard) = self.cooldown_until.lock()
            && let Some(slot) = guard.get_mut(idx)
        {
            *slot = Some(Instant::now() + self.config.cooldown);
        }
    }

    fn should_failover(&self, err: &CoreError) -> bool {
        if is_control_or_non_model_error(err) {
            return false;
        }
        if is_transient_error(err) {
            return true;
        }
        self.config.fail_over_on_all_model_errors && matches!(err, CoreError::Model(_))
    }

    fn prepare_request(request: &LlmRequest, target: &FailoverTarget) -> LlmRequest {
        let mut req = request.clone();
        if let Some(model_override) = &target.model_override {
            req.model = model_override.clone();
        }
        req
    }
}

#[async_trait]
impl LlmProvider for FailoverProviderPool {
    fn provider_id(&self) -> &str {
        &self.pool_id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let candidates = self.candidate_indices()?;
        if candidates.is_empty() {
            return Err(CoreError::Model(format!(
                "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                self.targets.len(),
                self.pool_id
            )));
        }

        let mut failures = Vec::new();
        for idx in candidates {
            let target = &self.targets[idx];
            let req = Self::prepare_request(&request, target);
            match target.provider.complete(req).await {
                Ok(resp) => return Ok(resp),
                Err(err) => {
                    if !self.should_failover(&err) {
                        return Err(err);
                    }
                    self.mark_cooldown(idx);
                    failures.push(format!("{}: {err}", target.provider.provider_id()));
                }
            }
        }

        Err(CoreError::Model(format!(
            "[transient:exhausted] all healthy providers in failover pool '{}' failed: {}",
            self.pool_id,
            failures.join("; ")
        )))
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let candidates = self.candidate_indices()?;
        if candidates.is_empty() {
            return Err(CoreError::Model(format!(
                "[transient:cooldown] all {} providers in failover pool '{}' are in cooldown",
                self.targets.len(),
                self.pool_id
            )));
        }

        let mut failures = Vec::new();
        for idx in candidates {
            let target = &self.targets[idx];
            let req = Self::prepare_request(&request, target);
            match target.provider.stream(req).await {
                Ok(mut inner_rx) => match inner_rx.recv().await {
                    Some(Ok(first_chunk)) => {
                        let (tx, rx) = tokio::sync::mpsc::channel(64);
                        if tx.send(Ok(first_chunk)).await.is_ok() {
                            tokio::spawn(async move {
                                while let Some(item) = inner_rx.recv().await {
                                    if tx.send(item).await.is_err() {
                                        break;
                                    }
                                }
                            });
                        }
                        return Ok(rx);
                    }
                    Some(Err(err)) => {
                        if !self.should_failover(&err) {
                            return Err(err);
                        }
                        self.mark_cooldown(idx);
                        failures.push(format!("{}: {err}", target.provider.provider_id()));
                    }
                    None => {
                        let (_tx, rx) = tokio::sync::mpsc::channel(1);
                        return Ok(rx);
                    }
                },
                Err(err) => {
                    if !self.should_failover(&err) {
                        return Err(err);
                    }
                    self.mark_cooldown(idx);
                    failures.push(format!("{}: {err}", target.provider.provider_id()));
                }
            }
        }

        Err(CoreError::Model(format!(
            "[transient:exhausted] all healthy providers in failover pool '{}' failed to start stream: {}",
            self.pool_id,
            failures.join("; ")
        )))
    }
}
