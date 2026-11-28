use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use qioqio_core::{CoreError, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream};

#[derive(Clone, Debug)]
struct PrefixBaseline {
    hash: String,
    static_system_prefix: String,
    tool_names: Vec<String>,
}

/// Stateful validator that enforces R1.4 KV-cache prefix stability across requests.
///
/// The first validated request establishes the baseline `(static_system_prefix, tools)` hash.
/// Subsequent requests fail closed with `CoreError::Model` if `static_system_prefix` changes,
/// tools are added/removed/modified, or `tools` are reordered. Changes to `visible_tool_mask`
/// and JSON object key insertion order remain allowed.
#[derive(Debug, Default)]
pub struct PrefixValidator {
    baseline: Mutex<Option<PrefixBaseline>>,
}

impl PrefixValidator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn baseline_hash(&self) -> Option<String> {
        self.baseline
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|b| b.hash.clone()))
    }

    pub fn reset(&self) {
        if let Ok(mut guard) = self.baseline.lock() {
            *guard = None;
        }
    }

    pub fn validate(&self, request: &LlmRequest) -> CoreResult<()> {
        let current_hash = request.prefix_hash();
        let current_tool_names: Vec<String> =
            request.tools.iter().map(|t| t.name.clone()).collect();

        let mut guard = self.baseline.lock().map_err(|_| {
            CoreError::InvalidState("prefix validator mutex poisoned".to_owned())
        })?;

        match guard.as_ref() {
            None => {
                *guard = Some(PrefixBaseline {
                    hash: current_hash,
                    static_system_prefix: request.static_system_prefix.clone(),
                    tool_names: current_tool_names,
                });
                Ok(())
            }
            Some(baseline) if baseline.hash == current_hash => Ok(()),
            Some(baseline) => {
                let reason = if baseline.static_system_prefix != request.static_system_prefix {
                    "static_system_prefix mutated mid-session"
                } else if baseline.tool_names != current_tool_names {
                    "tool list order or membership mutated mid-session"
                } else {
                    "tool definition/schema mutated mid-session"
                };
                Err(CoreError::Model(format!(
                    "[permanent:prefix_mutation] KV-cache prefix stability violated ({reason}): \
                     expected hash {}, got {current_hash}",
                    baseline.hash
                )))
            }
        }
    }
}

/// `LlmProvider` decorator enforcing KV-cache prefix stability on every `complete` and `stream` call.
pub struct PrefixStabilityGuard {
    inner: Arc<dyn LlmProvider>,
    validator: PrefixValidator,
    epoch: AtomicU64,
}

impl PrefixStabilityGuard {
    pub fn new(inner: Arc<dyn LlmProvider>) -> Self {
        Self {
            inner,
            validator: PrefixValidator::new(),
            epoch: AtomicU64::new(0),
        }
    }

    pub fn from_provider<P: LlmProvider + 'static>(inner: P) -> Self {
        Self::new(Arc::new(inner))
    }

    pub fn validate(&self, request: &LlmRequest) -> CoreResult<()> {
        self.validator.validate(request)
    }

    pub fn baseline_hash(&self) -> Option<String> {
        self.validator.baseline_hash()
    }

    pub fn reset(&self) {
        self.validator.reset();
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    pub fn inner(&self) -> &Arc<dyn LlmProvider> {
        &self.inner
    }
}

#[async_trait]
impl LlmProvider for PrefixStabilityGuard {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.validator.validate(&request)?;
        self.inner.complete(request).await
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        self.validator.validate(&request)?;
        self.inner.stream(request).await
    }
}
