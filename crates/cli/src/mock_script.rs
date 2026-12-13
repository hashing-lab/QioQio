use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, ToolCallId,
    ToolCallSpec,
};
use qioqio_evals::{MockErrorKind, MockScript, MockTurn, MockTurnAction};

/// Shared deterministic scripted mock LLM backing one or more role-scoped providers.
pub struct ScriptedMockLlm {
    provider_id: String,
    initial_roles: Vec<String>,
    turns: Mutex<VecDeque<MockTurn>>,
    permanent_error: Mutex<Option<String>>,
}

impl ScriptedMockLlm {
    pub fn from_file(path: &Path) -> CoreResult<Arc<Self>> {
        let script = MockScript::from_file(path)
            .map_err(|e| CoreError::Model(format!("[permanent:mock_script] {e}")))?;
        Ok(Arc::new(Self::from_script("mock-script", script)))
    }

    pub fn from_script(provider_id: impl Into<String>, script: MockScript) -> Self {
        let initial_roles: Vec<String> = script.turns.iter().map(|t| t.role.clone()).collect();
        Self {
            provider_id: provider_id.into(),
            initial_roles,
            turns: Mutex::new(VecDeque::from(script.turns)),
            permanent_error: Mutex::new(None),
        }
    }

    pub fn provider_for_role(self: &Arc<Self>, role: impl Into<String>) -> Arc<dyn LlmProvider> {
        Arc::new(RoleScopedMockProvider {
            role: role.into(),
            inner: Arc::clone(self),
        })
    }

    pub fn has_unconsumed_role(&self, role: &str) -> bool {
        let Ok(guard) = self.turns.lock() else {
            return false;
        };
        guard
            .iter()
            .any(|t| t.role.eq_ignore_ascii_case(role))
    }

    pub fn initial_has_role(&self, role: &str) -> bool {
        self.initial_roles
            .iter()
            .any(|r| r.eq_ignore_ascii_case(role))
    }

    fn pop_turn_for_role(&self, role: &str) -> Option<MockTurn> {
        let mut guard = self.turns.lock().ok()?;
        if let Some(idx) = guard.iter().position(|t| t.role.eq_ignore_ascii_case(role)) {
            return guard.remove(idx);
        }
        // Fallback: if no turn matches the exact requested role, pop sequentially
        // (supports single-role "worker" scripts running on profiles whose default_role is "planner"/"reviewer").
        guard.pop_front()
    }

    pub fn complete_for_role(&self, role: &str, request: &LlmRequest) -> CoreResult<LlmResponse> {
        if let Ok(perm) = self.permanent_error.lock()
            && let Some(msg) = perm.as_ref()
        {
            return Err(CoreError::Model(msg.clone()));
        }

        let Some(turn) = self.pop_turn_for_role(role) else {
            return Err(CoreError::Model(format!(
                "[permanent:exhausted] MockLlmProvider turn queue exhausted for role '{role}'"
            )));
        };

        match turn.action {
            MockTurnAction::Error => {
                let err_spec = turn.error.ok_or_else(|| {
                    CoreError::Model("[permanent:invalid_mock] error turn missing 'error' object".to_owned())
                })?;
                match err_spec.kind {
                    MockErrorKind::Permanent => {
                        let msg = if err_spec.message.contains("[permanent") {
                            err_spec.message
                        } else {
                            format!("[permanent:error] {}", err_spec.message)
                        };
                        if let Ok(mut perm) = self.permanent_error.lock() {
                            *perm = Some(msg.clone());
                        }
                        Err(CoreError::Model(msg))
                    }
                    MockErrorKind::TransientRateLimit | MockErrorKind::TransientUnavailable => {
                        let code = err_spec.code.unwrap_or(match err_spec.kind {
                            MockErrorKind::TransientRateLimit => 429,
                            _ => 503,
                        });
                        let msg = if err_spec.message.contains("[transient:") {
                            err_spec.message
                        } else {
                            format!("[transient:{code}] {}", err_spec.message)
                        };
                        Err(CoreError::Model(msg))
                    }
                }
            }
            MockTurnAction::Response => {
                let resp = turn.response.ok_or_else(|| {
                    CoreError::Model(
                        "[permanent:invalid_mock] response turn missing 'response' object".to_owned(),
                    )
                })?;
                let model = if resp.model.trim().is_empty() {
                    request.model.clone()
                } else {
                    resp.model
                };
                let tool_calls: Vec<ToolCallSpec> = resp
                    .tool_calls
                    .into_iter()
                    .map(|tc| ToolCallSpec {
                        call_id: ToolCallId::from_string(tc.call_id),
                        name: tc.name,
                        arguments: tc.arguments,
                        opaque_state: tc.opaque_state,
                    })
                    .collect();
                let finish_reason = parse_finish_reason(&resp.finish_reason, !tool_calls.is_empty());
                Ok(LlmResponse {
                    model,
                    content: resp.content,
                    reasoning_content: resp.reasoning_content,
                    tool_calls,
                    usage: resp.usage,
                    finish_reason,
                    opaque_state: None,
                })
            }
        }
    }
}

fn parse_finish_reason(raw: &str, has_tools: bool) -> FinishReason {
    match raw.trim().to_ascii_lowercase().as_str() {
        "stop" => FinishReason::Stop,
        "tool_calls" => FinishReason::ToolCalls,
        "length" => FinishReason::Length,
        "content_filter" => FinishReason::ContentFilter,
        "" => {
            if has_tools {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }
        }
        other => FinishReason::Other(other.to_owned()),
    }
}

pub struct RoleScopedMockProvider {
    role: String,
    inner: Arc<ScriptedMockLlm>,
}

#[async_trait]
impl LlmProvider for RoleScopedMockProvider {
    fn provider_id(&self) -> &str {
        &self.inner.provider_id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        // Offline Desktop interaction tests need a predictable window between
        // native steps. This mock-only setting never changes a live provider.
        if let Some(ms) = std::env::var("QIOQIO_MOCK_RESPONSE_DELAY_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            tokio::time::sleep(std::time::Duration::from_millis(ms.min(2000))).await;
        }
        self.inner.complete_for_role(&self.role, &request)
    }
}
