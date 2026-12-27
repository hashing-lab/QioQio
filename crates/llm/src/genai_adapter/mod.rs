use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use genai::Client;
use genai::resolver::ServiceTargetResolver;
use genai::ServiceTarget;

use qioqio_core::{CoreError, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream};

use crate::error::{map_genai_error, rejection_facts};
use crate::output_ceiling::{
    CeilingPlan, EndpointInfo, OutputCeiling, ProbeBudget, RejectionAction,
};

mod config;
mod request_map;
mod response_map;
mod stream;
mod stream_exec;
#[cfg(test)]
mod wire_policy_tests;

pub use config::{
    AnthropicEffortRelayMode, EffectiveWireSettings, EndpointOverride, GenaiProviderConfig,
    MinEffortFloorScope, ModelWireOverride, RoleBudgetTokens, scope_thinking_budget_tokens,
};
pub(crate) use config::model_glob_matches;
use config::{apply_endpoint_override, longest_prefix_override};
use request_map::{
    is_budget_tokens_unsupported_error, is_medium_effort_unsupported_error,
    is_tool_choice_none_unsupported_error, is_tool_choice_required_unsupported_error,
    resolved_anthropic_cache_control, should_preserve_wrapup_tools, to_genai_options,
    to_genai_request,
};
use response_map::from_genai_response;
use stream_exec::{hint_stream, sanitize_malformed_tool_calls};

const OPAQUE_STATE_VERSION: u64 = 1;

/// Why one attempt at a model call failed, before the failure is flattened into a
/// `CoreError`. The ceiling manager inspects the raw transport error to decide whether the
/// same node can simply retry with a revised output cap.
enum AttemptError {
    Genai {
        err: genai::Error,
        sent_budget_tokens: bool,
        sent_tool_choice_none: bool,
        sent_tool_choice_required: bool,
        sent_medium_effort: bool,
    },
    Timeout(String),
    /// Already a `CoreError` with nothing left to learn from it.
    Surface(CoreError),
}

/// The move chosen after a rejected attempt.
enum Next {
    Retry(CeilingPlan),
    Respond(LlmResponse),
}

/// Thin `LlmProvider` adapter backed by `genai = "0.7.5"`.
///
/// All `genai` types remain strictly private to this module.
pub struct GenaiLlmProvider {
    config: GenaiProviderConfig,
    client: Client,
    budget_tokens_supported: AtomicBool,
    wrapup_tool_choice_none_supported: AtomicBool,
    salvage_tool_choice_required_supported: AtomicBool,
    medium_effort_supported: AtomicBool,
}

impl std::fmt::Debug for GenaiLlmProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenaiLlmProvider")
            .field("provider_id", &self.config.provider_id)
            .field("capture_reasoning_content", &self.config.capture_reasoning_content)
            .field("has_default_endpoint", &self.config.default_endpoint.is_some())
            .field("prefix_override_count", &self.config.per_prefix_overrides.len())
            .finish()
    }
}

impl GenaiLlmProvider {
    pub fn new(config: GenaiProviderConfig) -> CoreResult<Self> {
        if let Some(ep) = &config.default_endpoint {
            ep.validate()?;
        }
        for ep in config.per_prefix_overrides.values() {
            ep.validate()?;
        }

        let mut builder = Client::builder();
        if config.default_endpoint.is_some() || !config.per_prefix_overrides.is_empty() {
            let default_ep = config.default_endpoint.clone();
            let prefix_eps: Vec<(String, EndpointOverride)> = config
                .per_prefix_overrides
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();

            let resolver = ServiceTargetResolver::from_resolver_fn(
                move |mut target: ServiceTarget| -> genai::resolver::Result<ServiceTarget> {
                    let model_str = target.model.model_name.to_string();
                    let matched = longest_prefix_override(
                        &model_str,
                        prefix_eps.iter().map(|(prefix, ep)| (prefix.as_str(), ep)),
                    );

                    if let Some(ep) = matched.or(default_ep.as_ref()) {
                        apply_endpoint_override(&mut target, ep);
                    }
                    Ok(target)
                },
            );
            builder = builder.with_service_target_resolver(resolver);
        }

        let client = builder.build().map_err(map_genai_error)?;
        Ok(Self {
            config,
            client,
            budget_tokens_supported: AtomicBool::new(true),
            wrapup_tool_choice_none_supported: AtomicBool::new(true),
            salvage_tool_choice_required_supported: AtomicBool::new(true),
            medium_effort_supported: AtomicBool::new(true),
        })
    }

    pub fn with_default_client() -> CoreResult<Self> {
        Self::new(GenaiProviderConfig::default())
    }

    pub fn config(&self) -> &GenaiProviderConfig {
        &self.config
    }

    /// Returns `true` while `thinking.budget_tokens` has not been rejected by the upstream gateway.
    pub fn budget_tokens_supported(&self) -> bool {
        self.budget_tokens_supported.load(Ordering::Relaxed)
    }

    /// Returns `true` while keeping `tools` + `tool_choice: none` on `WrapUp` turns has not been
    /// rejected by the upstream gateway.
    pub fn wrapup_tool_choice_none_supported(&self) -> bool {
        self.wrapup_tool_choice_none_supported
            .load(Ordering::Relaxed)
    }

    /// Returns `true` while forced tool selection (`tool_choice: required`/`any`) on salvage turns
    /// has not been rejected by the upstream gateway.
    pub fn salvage_tool_choice_required_supported(&self) -> bool {
        self.salvage_tool_choice_required_supported
            .load(Ordering::Relaxed)
    }

    /// Adaptive output-ceiling manager consulted before every request.
    pub fn output_ceiling(&self) -> &OutputCeiling {
        &self.config.output_ceiling
    }

    /// Endpoint identity (wire protocol + custom base URL) the request will actually hit,
    /// resolved exactly the way `exec_chat` resolves it.
    async fn resolve_endpoint(&self, model: &str) -> EndpointInfo {
        let adapter_kind = self
            .client
            .resolve_service_target(model)
            .await
            .map(|target| target.model.adapter_kind.as_lower_str().to_owned())
            .unwrap_or_default();
        EndpointInfo::new(&adapter_kind, self.config.custom_base_url(model))
    }

    async fn plan_request(&self, request: &LlmRequest) -> CeilingPlan {
        let endpoint = self.resolve_endpoint(&request.model).await;
        self.config.output_ceiling.plan(request, &endpoint)
    }

    fn probe_budget(&self) -> ProbeBudget {
        ProbeBudget::new(self.config.output_ceiling.policy().max_probe_retries)
    }

    fn deadline(request: &LlmRequest) -> Option<tokio::time::Instant> {
        request
            .timeout_ms
            .map(|ms| tokio::time::Instant::now() + Duration::from_millis(ms))
    }

    fn handshake_timeout_ms(&self, request: &LlmRequest) -> Option<u64> {
        match (self.config.handshake_timeout_ms, request.timeout_ms) {
            (Some(h), Some(r)) => Some(h.min(r)),
            (Some(h), None) => Some(h),
            (None, Some(r)) => Some(r),
            (None, None) => None,
        }
    }

    fn handshake_deadline(&self, request: &LlmRequest) -> (Option<tokio::time::Instant>, Option<u64>) {
        let ms = self.handshake_timeout_ms(request);
        (
            ms.map(|m| tokio::time::Instant::now() + Duration::from_millis(m)),
            ms,
        )
    }

    fn complete_deadline(&self, request: &LlmRequest) -> (Option<tokio::time::Instant>, Option<u64>) {
        let ms = request.timeout_ms.or(self.config.handshake_timeout_ms);
        (
            ms.map(|m| tokio::time::Instant::now() + Duration::from_millis(m)),
            ms,
        )
    }

    /// Shared tail of `complete` and `stream`: maps a failed attempt onto the ceiling
    /// manager's verdict. Probing retries never leave this node, so the failover pool
    /// never sees them.
    fn handle_rejection(
        &self,
        request: &LlmRequest,
        attempt: &CeilingPlan,
        err: genai::Error,
        budget: &mut ProbeBudget,
    ) -> CoreResult<Next> {
        let mut facts = rejection_facts(&err);
        // The headroom math needs an input estimate; only request-shape rejections can.
        if facts
            .http_status
            .is_some_and(|status| crate::output_ceiling::REJECTION_STATUSES.contains(&status))
        {
            facts.estimated_input_tokens = Some(crate::output_ceiling::estimate_input_tokens(request));
        }
        match self
            .config
            .output_ceiling
            .on_rejection(attempt, &facts, budget)
        {
            RejectionAction::Retry(next) => Ok(Next::Retry(next)),
            RejectionAction::TruncatedToolCalls(resp) => Ok(Next::Respond(resp)),
            RejectionAction::PassThrough => Err(map_genai_error(err)),
            RejectionAction::Exhausted => {
                Err(self.config.output_ceiling.exhausted_error(attempt, &facts))
            }
        }
    }

    async fn exec_complete(
        &self,
        request: &LlmRequest,
        attempt: &CeilingPlan,
        deadline: Option<tokio::time::Instant>,
        timeout_ms: Option<u64>,
    ) -> Result<LlmResponse, AttemptError> {
        let model = request.model.clone();
        let coalesce_anthropic = attempt.endpoint.adapter_kind == "anthropic"
            || self.config.uses_anthropic_adapter(&request.model);
        let allow_wrapup_tc = self.wrapup_tool_choice_none_supported.load(Ordering::Relaxed);
        let preserve_wrapup_tools = should_preserve_wrapup_tools(request, allow_wrapup_tc);
        let anthropic_cc =
            resolved_anthropic_cache_control(request, &self.config, coalesce_anthropic);
        let chat_req = to_genai_request(
            request,
            self.config.use_previous_response_id,
            coalesce_anthropic,
            preserve_wrapup_tools,
            anthropic_cc,
        );
        let allow_budget = self.budget_tokens_supported.load(Ordering::Relaxed);
        let allow_force_tc = self
            .salvage_tool_choice_required_supported
            .load(Ordering::Relaxed);
        let allow_medium = self.medium_effort_supported.load(Ordering::Relaxed);
        let built = to_genai_options(
            request,
            &self.config,
            false,
            attempt.max_tokens,
            allow_budget,
            preserve_wrapup_tools,
            allow_force_tc,
            allow_medium,
        );
        let sent_budget_tokens = built.sent_budget_tokens;
        let sent_tool_choice_none = built.sent_tool_choice_none;
        let sent_tool_choice_required = built.sent_tool_choice_required;
        let sent_medium_effort = built.sent_medium_effort;
        if let Some(label) = &built.wire_effort_label {
            crate::reasoning_guard::record_active_wire_effort(label);
        }

        let fut = self
            .client
            .exec_chat(model.as_str(), chat_req, Some(&built.options));
        let resp = match deadline {
            Some(dl) => tokio::time::timeout_at(dl, fut)
                .await
                .map_err(|_| {
                    AttemptError::Timeout(format!(
                        "[transient:timeout] request timed out after {}ms",
                        timeout_ms.unwrap_or(0)
                    ))
                })?,
            None => fut.await,
        }
        .map_err(|err| AttemptError::Genai {
            err,
            sent_budget_tokens,
            sent_tool_choice_none,
            sent_tool_choice_required,
            sent_medium_effort,
        })?;

        Ok(from_genai_response(resp, &model))
    }
}

#[async_trait]
impl LlmProvider for GenaiLlmProvider {
    fn provider_id(&self) -> &str {
        &self.config.provider_id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let mut attempt = self.plan_request(&request).await;
        let (deadline, timeout_ms) = self.complete_deadline(&request);
        let mut budget = self.probe_budget();
        let mut retried_budget_fallback = false;
        let mut retried_tool_choice_fallback = false;
        let mut retried_force_tool_choice_fallback = false;
        let mut retried_medium_effort_fallback = false;
        loop {
            match self.exec_complete(&request, &attempt, deadline, timeout_ms).await {
                Ok(mut resp) => {
                    self.config
                        .output_ceiling
                        .observe_response(&attempt, &mut resp);
                    sanitize_malformed_tool_calls(&mut resp);
                    return Ok(resp);
                }
                Err(AttemptError::Genai {
                    err,
                    sent_budget_tokens,
                    sent_tool_choice_none,
                    sent_tool_choice_required,
                    sent_medium_effort,
                }) => {
                    if sent_medium_effort
                        && !retried_medium_effort_fallback
                        && is_medium_effort_unsupported_error(&err)
                    {
                        self.medium_effort_supported.store(false, Ordering::Relaxed);
                        retried_medium_effort_fallback = true;
                        tracing::warn!(
                            provider = %self.config.provider_id,
                            model = %request.model,
                            "gateway rejected medium reasoning_effort; latching medium off and retrying with high"
                        );
                        continue;
                    }
                    if sent_tool_choice_none
                        && !retried_tool_choice_fallback
                        && is_tool_choice_none_unsupported_error(&err)
                    {
                        self.wrapup_tool_choice_none_supported
                            .store(false, Ordering::Relaxed);
                        retried_tool_choice_fallback = true;
                        tracing::warn!(
                            provider = %self.config.provider_id,
                            model = %request.model,
                            "gateway rejected wrapup tool_choice=none; latching off and retrying without tools"
                        );
                        continue;
                    }
                    if sent_tool_choice_required
                        && !retried_force_tool_choice_fallback
                        && is_tool_choice_required_unsupported_error(&err)
                    {
                        self.salvage_tool_choice_required_supported
                            .store(false, Ordering::Relaxed);
                        retried_force_tool_choice_fallback = true;
                        tracing::warn!(
                            provider = %self.config.provider_id,
                            model = %request.model,
                            "gateway rejected forced salvage tool_choice; latching off and retrying"
                        );
                        continue;
                    }
                    if sent_budget_tokens
                        && !retried_budget_fallback
                        && is_budget_tokens_unsupported_error(&err)
                    {
                        self.budget_tokens_supported.store(false, Ordering::Relaxed);
                        retried_budget_fallback = true;
                        tracing::warn!(
                            provider = %self.config.provider_id,
                            model = %request.model,
                            "gateway rejected thinking.budget_tokens; latching capability off and retrying effort-only"
                        );
                        continue;
                    }
                    match self.handle_rejection(&request, &attempt, err, &mut budget)? {
                        Next::Retry(next) => attempt = next,
                        Next::Respond(resp) => return Ok(resp),
                    }
                }
                Err(AttemptError::Timeout(msg)) => return Err(CoreError::Model(msg)),
                Err(AttemptError::Surface(err)) => return Err(err),
            }
        }
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let mut attempt = self.plan_request(&request).await;
        let (handshake_deadline, handshake_ms) = self.handshake_deadline(&request);
        // When `stream_idle_timeout_ms` is active, chunk liveness governs the open stream
        // so long thinking/generation streams are not killed mid-stream at the handshake
        // wall deadline (`request.timeout_ms`).
        let stream_deadline = if self.config.stream_idle_timeout_ms.is_some() {
            None
        } else {
            Self::deadline(&request)
        };
        let mut budget = self.probe_budget();
        let mut retried_budget_fallback = false;
        let mut retried_tool_choice_fallback = false;
        let mut retried_force_tool_choice_fallback = false;
        let mut retried_medium_effort_fallback = false;
        let handshake = loop {
            match self
                .open_stream(&request, &attempt, handshake_deadline, handshake_ms)
                .await
            {
                Ok(handshake) => break handshake,
                Err(AttemptError::Genai {
                    err,
                    sent_budget_tokens,
                    sent_tool_choice_none,
                    sent_tool_choice_required,
                    sent_medium_effort,
                }) => {
                    if sent_medium_effort
                        && !retried_medium_effort_fallback
                        && is_medium_effort_unsupported_error(&err)
                    {
                        self.medium_effort_supported.store(false, Ordering::Relaxed);
                        retried_medium_effort_fallback = true;
                        tracing::warn!(
                            provider = %self.config.provider_id,
                            model = %request.model,
                            "gateway rejected medium reasoning_effort during stream handshake; latching medium off and retrying with high"
                        );
                        continue;
                    }
                    if sent_tool_choice_none
                        && !retried_tool_choice_fallback
                        && is_tool_choice_none_unsupported_error(&err)
                    {
                        self.wrapup_tool_choice_none_supported
                            .store(false, Ordering::Relaxed);
                        retried_tool_choice_fallback = true;
                        tracing::warn!(
                            provider = %self.config.provider_id,
                            model = %request.model,
                            "gateway rejected wrapup tool_choice=none during stream handshake; latching off and retrying without tools"
                        );
                        continue;
                    }
                    if sent_tool_choice_required
                        && !retried_force_tool_choice_fallback
                        && is_tool_choice_required_unsupported_error(&err)
                    {
                        self.salvage_tool_choice_required_supported
                            .store(false, Ordering::Relaxed);
                        retried_force_tool_choice_fallback = true;
                        tracing::warn!(
                            provider = %self.config.provider_id,
                            model = %request.model,
                            "gateway rejected forced salvage tool_choice during stream handshake; latching off and retrying"
                        );
                        continue;
                    }
                    if sent_budget_tokens
                        && !retried_budget_fallback
                        && is_budget_tokens_unsupported_error(&err)
                    {
                        self.budget_tokens_supported.store(false, Ordering::Relaxed);
                        retried_budget_fallback = true;
                        tracing::warn!(
                            provider = %self.config.provider_id,
                            model = %request.model,
                            "gateway rejected thinking.budget_tokens during stream handshake; latching capability off and retrying effort-only"
                        );
                        continue;
                    }
                    match self.handle_rejection(&request, &attempt, err, &mut budget)? {
                        Next::Retry(next) => attempt = next,
                        Next::Respond(resp) => return Ok(hint_stream(resp)),
                    }
                }
                Err(AttemptError::Timeout(msg)) => return Err(CoreError::Model(msg)),
                Err(AttemptError::Surface(err)) => return Err(err),
            }
        };
        Ok(self
            .forward_stream(
                handshake,
                attempt,
                stream_deadline,
                request.timeout_ms,
                self.config.stream_idle_timeout_ms,
            )
            .await)
    }
}
