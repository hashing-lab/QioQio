use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use genai::Client;
use genai::chat::ChatStreamEvent;
use genai::resolver::ServiceTargetResolver;
use genai::ServiceTarget;

use qioqio_core::{CoreError, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream};

use crate::error::map_genai_error;

mod config;
mod request_map;
mod response_map;
mod stream;

pub use config::{EndpointOverride, GenaiProviderConfig};
use config::apply_endpoint_override;
use request_map::{to_genai_options, to_genai_request};
use response_map::from_genai_response;
use stream::{EventAction, ToolCallTrack, process_stream_event};

const OPAQUE_STATE_VERSION: u64 = 1;

/// Thin `LlmProvider` adapter backed by `genai = "0.7.5"`.
///
/// All `genai` types remain strictly private to this module.
pub struct GenaiLlmProvider {
    config: GenaiProviderConfig,
    client: Client,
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
                    let matched_prefix = prefix_eps
                        .iter()
                        .filter(|(prefix, _)| model_str.starts_with(prefix.as_str()))
                        .max_by_key(|(prefix, _)| prefix.len())
                        .map(|(_, ep)| ep);

                    if let Some(ep) = matched_prefix.or(default_ep.as_ref()) {
                        apply_endpoint_override(&mut target, ep);
                    }
                    Ok(target)
                },
            );
            builder = builder.with_service_target_resolver(resolver);
        }

        let client = builder.build().map_err(map_genai_error)?;
        Ok(Self { config, client })
    }

    pub fn with_default_client() -> CoreResult<Self> {
        Self::new(GenaiProviderConfig::default())
    }

    pub fn config(&self) -> &GenaiProviderConfig {
        &self.config
    }
}

#[async_trait]
impl LlmProvider for GenaiLlmProvider {
    fn provider_id(&self) -> &str {
        &self.config.provider_id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let model = request.model.clone();
        let chat_req = to_genai_request(&request, self.config.use_previous_response_id);
        let options = to_genai_options(&request, &self.config, false);

        let fut = self.client.exec_chat(model.as_str(), chat_req, Some(&options));
        let resp = match request.timeout_ms {
            Some(ms) => tokio::time::timeout(Duration::from_millis(ms), fut)
                .await
                .map_err(|_| {
                    CoreError::Model(format!(
                        "[transient:timeout] request timed out after {ms}ms"
                    ))
                })?
                .map_err(map_genai_error)?,
            None => fut.await.map_err(map_genai_error)?,
        };

        Ok(from_genai_response(resp, &model))
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let model = request.model.clone();
        let chat_req = to_genai_request(&request, self.config.use_previous_response_id);
        let options = to_genai_options(&request, &self.config, true);

        let deadline = request
            .timeout_ms
            .map(|ms| tokio::time::Instant::now() + Duration::from_millis(ms));

        let fut = self
            .client
            .exec_chat_stream(model.as_str(), chat_req, Some(&options));
        let stream_resp = match deadline {
            Some(dl) => tokio::time::timeout_at(dl, fut)
                .await
                .map_err(|_| {
                    CoreError::Model(format!(
                        "[transient:timeout] stream handshake timed out after {}ms",
                        request.timeout_ms.unwrap_or(0)
                    ))
                })?
                .map_err(map_genai_error)?,
            None => fut.await.map_err(map_genai_error)?,
        };

        let resolved_model = {
            let name = stream_resp.model_iden.model_name.to_string();
            if name.is_empty() { model } else { name }
        };

        let mut genai_stream = stream_resp.stream;

        // `genai::EventSourceStream` emits a synthetic `ChatStreamEvent::Start` before
        // executing the underlying HTTP request. Advance past `Start` / `Heartbeat` until
        // the first real response event, error, timeout, or EOF arrives.
        let first_event = loop {
            let next_fut = genai_stream.next();
            let item = match deadline {
                Some(dl) => tokio::time::timeout_at(dl, next_fut)
                    .await
                    .map_err(|_| {
                        CoreError::Model(format!(
                            "[transient:timeout] stream handshake timed out after {}ms",
                            request.timeout_ms.unwrap_or(0)
                        ))
                    })?,
                None => next_fut.await,
            };

            match item {
                Some(Ok(ChatStreamEvent::Start | ChatStreamEvent::Heartbeat)) => continue,
                Some(Ok(event)) => break event,
                Some(Err(err)) => return Err(map_genai_error(err)),
                None => {
                    return Err(CoreError::Model(
                        "[transient:network] stream closed before StreamEnd event".to_owned(),
                    ));
                }
            }
        };

        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let mut tracks: Vec<ToolCallTrack> = Vec::new();
        if matches!(
            process_stream_event(first_event, &mut tracks, &resolved_model, &tx).await,
            EventAction::Finish
        ) {
            return Ok(rx);
        }

        tokio::spawn(async move {
            while let Some(item) = genai_stream.next().await {
                match item {
                    Ok(event) => {
                        if matches!(
                            process_stream_event(event, &mut tracks, &resolved_model, &tx).await,
                            EventAction::Finish
                        ) {
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(map_genai_error(err))).await;
                        return;
                    }
                }
            }

            let _ = tx
                .send(Err(CoreError::Model(
                    "[transient:network] stream closed before StreamEnd event".to_owned(),
                )))
                .await;
        });

        Ok(rx)
    }
}
