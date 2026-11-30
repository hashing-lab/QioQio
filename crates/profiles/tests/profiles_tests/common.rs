use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, TokenUsage,
};


pub(crate) fn workspace_profiles_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("profiles")
}

pub(crate) struct MockLlmProvider {
    pub(crate) mode: MockMode,
}

pub(crate) enum MockMode {
    ReturnText(String),
    ReturnError(String),
    SleepMs(u64),
}

#[async_trait]
impl LlmProvider for MockLlmProvider {
    fn provider_id(&self) -> &str {
        "mock-classifier"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        match &self.mode {
            MockMode::ReturnText(text) => Ok(LlmResponse {
                model: request.model,
                content: text.clone(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 42,
                    output_tokens: 24,
                    ..Default::default()
                },
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            }),
            MockMode::ReturnError(msg) => Err(CoreError::Model(msg.clone())),
            MockMode::SleepMs(ms) => {
                tokio::time::sleep(Duration::from_millis(*ms)).await;
                Ok(LlmResponse {
                    model: request.model,
                    content: "{}".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            }
        }
    }
}
