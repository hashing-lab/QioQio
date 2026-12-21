use std::collections::HashMap;

use qioqio_core::{EventId, LlmStreamChunk, ModelStreamUpdate};
use qioqio_plugins::m10_safety_guard::Redactor;

use crate::policy::SecretRedactor;

#[derive(Default)]
pub(super) struct StreamPreviews {
    requests: HashMap<EventId, TextPreview>,
}

#[derive(Default)]
struct TextPreview {
    text: String,
    reasoning: String,
}

impl StreamPreviews {
    pub(super) fn clear(&mut self) {
        self.requests.clear();
    }

    /// Flushes any trailing buffered reasoning/text held back for whitespace-bounded secret
    /// redaction once a model step finishes (`ModelResponse` / `ToolCall`), so non-whitespace
    /// CJK suffixes and final words are never clipped before tool execution.
    pub(super) async fn flush_all(
        &mut self,
        redactor: &SecretRedactor,
        safety_redactor: Option<&Redactor>,
    ) -> Vec<(EventId, ModelStreamUpdate)> {
        let mut out = Vec::new();
        for (request_id, preview) in self.requests.drain() {
            if !preview.reasoning.is_empty() {
                let safe = redact_with_safety_guard(
                    redactor.redact_str(&preview.reasoning),
                    safety_redactor,
                )
                .await;
                if !safe.is_empty() {
                    out.push((
                        request_id.clone(),
                        ModelStreamUpdate::Delta(LlmStreamChunk::ReasoningDelta(safe)),
                    ));
                }
            }
            if !preview.text.is_empty() {
                let safe = redact_with_safety_guard(
                    redactor.redact_str(&preview.text),
                    safety_redactor,
                )
                .await;
                if !safe.is_empty() {
                    out.push((
                        request_id,
                        ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(safe)),
                    ));
                }
            }
        }
        out
    }

    pub(super) async fn redact(
        &mut self,
        request_id: &EventId,
        update: ModelStreamUpdate,
        redactor: &SecretRedactor,
        safety_redactor: Option<&Redactor>,
    ) -> Vec<ModelStreamUpdate> {
        let ModelStreamUpdate::Delta(delta) = update else {
            self.requests.remove(request_id);
            return vec![update];
        };
        if !redactor.is_enabled() && safety_redactor.is_none() {
            return match delta {
                LlmStreamChunk::Done(_) => {
                    self.requests.remove(request_id);
                    Vec::new()
                }
                other => vec![ModelStreamUpdate::Delta(other)],
            };
        }

        match delta {
            LlmStreamChunk::TextDelta(text) => {
                let preview = self.requests.entry(request_id.clone()).or_default();
                let Some(safe) = redact_increment(&mut preview.text, &text, redactor) else {
                    return Vec::new();
                };
                let safe = redact_with_safety_guard(safe, safety_redactor).await;
                vec![ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(safe))]
            }
            LlmStreamChunk::ReasoningDelta(text) => {
                let preview = self.requests.entry(request_id.clone()).or_default();
                let Some(safe) = redact_increment(&mut preview.reasoning, &text, redactor) else {
                    return Vec::new();
                };
                let safe = redact_with_safety_guard(safe, safety_redactor).await;
                vec![ModelStreamUpdate::Delta(LlmStreamChunk::ReasoningDelta(safe))]
            }
            // Incomplete JSON may split a credential or its escapes. Live tool
            // progress can show the call's identity while finalized arguments
            // still go through the normal M10 and session redaction paths.
            LlmStreamChunk::ToolCallDelta {
                index,
                mut call_id,
                mut name,
                ..
            } => {
                for field in [&mut call_id, &mut name].into_iter().flatten() {
                    *field =
                        redact_with_safety_guard(redactor.redact_str(field), safety_redactor).await;
                }
                vec![ModelStreamUpdate::Delta(LlmStreamChunk::ToolCallDelta {
                    index,
                    call_id,
                    name,
                    arguments_delta: String::new(),
                })]
            }
            // The model stream for this request has completed: flush any trailing
            // buffered reasoning/text (especially non-whitespace CJK suffixes before
            // tool calls) after running full-context redaction on each remaining buffer.
            LlmStreamChunk::Done(_) => {
                let Some(preview) = self.requests.remove(request_id) else {
                    return Vec::new();
                };
                let mut flushed = Vec::new();
                if !preview.reasoning.is_empty() {
                    let safe = redact_with_safety_guard(
                        redactor.redact_str(&preview.reasoning),
                        safety_redactor,
                    )
                    .await;
                    if !safe.is_empty() {
                        flushed.push(ModelStreamUpdate::Delta(LlmStreamChunk::ReasoningDelta(safe)));
                    }
                }
                if !preview.text.is_empty() {
                    let safe = redact_with_safety_guard(
                        redactor.redact_str(&preview.text),
                        safety_redactor,
                    )
                    .await;
                    if !safe.is_empty() {
                        flushed.push(ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(safe)));
                    }
                }
                flushed
            }
        }
    }
}

async fn redact_with_safety_guard(text: String, safety_redactor: Option<&Redactor>) -> String {
    match safety_redactor {
        Some(redactor) => redactor.redact_str(&text).await,
        None => text,
    }
}

fn redact_increment(
    pending: &mut String,
    chunk: &str,
    redactor: &SecretRedactor,
) -> Option<String> {
    pending.push_str(chunk);
    let mut end = pending.rfind(char::is_whitespace)?;
    end += pending[end..].chars().next()?.len_utf8();

    // Multi-word secrets may continue across separators. Keep authentication
    // headers and PEM data for the final response's full-context redaction.
    let lower = pending.to_ascii_lowercase();
    for marker in ["authorization:", "-----begin"] {
        if let Some(start) = lower.find(marker) {
            end = end.min(start);
        }
    }
    for literal in redactor.snapshot_literals() {
        // A literal can contain whitespace. Keep any matching prefix that
        // straddles the release boundary, including a partially received one.
        let start = end.saturating_sub(literal.len().saturating_sub(1));
        let boundary = pending.floor_char_boundary(start);
        for (offset, _) in pending[boundary..end].char_indices() {
            let index = boundary + offset;
            let available = &pending[index..];
            if index + literal.len() > end
                && (literal.starts_with(available) || available.starts_with(&literal))
            {
                end = index;
                break;
            }
        }
    }
    (end > 0).then(|| redactor.redact_str(&pending.drain(..end).collect::<String>()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_split_across_chunks() {
        let redactor = SecretRedactor::from_profile(
            &qioqio_profiles::ProfileConfig::default(),
            vec!["two word secret".to_owned()],
        );
        assert!(redactor.is_enabled());
        let mut pending = String::new();
        assert_eq!(
            redact_increment(&mut pending, "safe two word ", &redactor).as_deref(),
            Some("safe ")
        );
        assert_eq!(
            redact_increment(&mut pending, "secret answer ", &redactor).as_deref(),
            Some("[REDACTED] answer ")
        );
        assert_eq!(
            redact_increment(&mut pending, "next Authorization: Bea", &redactor).as_deref(),
            Some("next ")
        );
        assert!(redact_increment(&mut pending, "rer sensitive-token ", &redactor).is_none());
    }

    #[tokio::test]
    async fn stream_uses_m10_patterns_when_session_secret_capture_is_disabled() {
        let mut profile = qioqio_profiles::ProfileConfig::default();
        profile
            .plugins
            .config
            .m10_safety_guard
            .redact_secrets_in_output = false;
        let redactor = SecretRedactor::from_profile(&profile, Vec::new());
        let guard = Redactor::new(&[]);
        let mut previews = StreamPreviews::default();
        let request = EventId::new();
        for (chunk, expected) in [
            ("see https://user:sec", "see "),
            ("ret@localhost then ", "[REDACTED]localhost then "),
        ] {
            let actual = previews
                .redact(
                    &request,
                    ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(chunk.to_owned())),
                    &redactor,
                    Some(&guard),
                )
                .await;
            assert_eq!(
                actual,
                vec![ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(
                    expected.to_owned()
                ))]
            );
        }
    }

    #[tokio::test]
    async fn done_flushes_trailing_cjk_and_reasoning_tails_with_redaction() {
        let profile = qioqio_profiles::ProfileConfig::default();
        let redactor = SecretRedactor::from_profile(&profile, vec!["secret-tok".to_owned()]);
        let guard = Redactor::new(&[]);
        let mut previews = StreamPreviews::default();
        let request = EventId::new();

        // Reasoning tail without trailing whitespace and Chinese text after last space.
        assert!(
            previews
                .redact(
                    &request,
                    ModelStreamUpdate::Delta(LlmStreamChunk::ReasoningDelta("Keep it ".into())),
                    &redactor,
                    Some(&guard),
                )
                .await
                .len()
                == 1
        );
        assert!(
            previews
                .redact(
                    &request,
                    ModelStreamUpdate::Delta(LlmStreamChunk::ReasoningDelta("short.".into())),
                    &redactor,
                    Some(&guard),
                )
                .await
                .is_empty()
        );
        let first_text = previews
            .redact(
                &request,
                ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(
                    "条目（内容是 @reviewer 的聊天记录，含secret-tok）。".into(),
                )),
                &redactor,
                Some(&guard),
            )
            .await;
        assert_eq!(
            first_text,
            vec![ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(
                "条目（内容是 @reviewer ".into()
            ))]
        );

        let flushed = previews
            .redact(
                &request,
                ModelStreamUpdate::Delta(LlmStreamChunk::Done(qioqio_core::LlmResponse {
                    content: String::new(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    finish_reason: qioqio_core::FinishReason::ToolCalls,
                    model: "mock".into(),
                    opaque_state: None,
                })),
                &redactor,
                Some(&guard),
            )
            .await;
        assert_eq!(
            flushed,
            vec![
                ModelStreamUpdate::Delta(LlmStreamChunk::ReasoningDelta("short.".into())),
                ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(
                    "的聊天记录，含[REDACTED]）。".into()
                )),
            ]
        );
    }

    #[tokio::test]
    async fn flush_all_drains_cjk_suffix_before_tool_call_without_done_chunk() {
        let profile = qioqio_profiles::ProfileConfig::default();
        let redactor = SecretRedactor::from_profile(&profile, Vec::new());
        let guard = Redactor::new(&[]);
        let mut previews = StreamPreviews::default();
        let request = EventId::new();

        let partial = previews
            .redact(
                &request,
                ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(
                    "另外我再把黑板清理一下（`core:plan` 之前被误写入聊天内容）：".into(),
                )),
                &redactor,
                Some(&guard),
            )
            .await;
        assert_eq!(
            partial,
            vec![ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(
                "另外我再把黑板清理一下（`core:plan` ".into()
            ))]
        );

        let drained = previews.flush_all(&redactor, Some(&guard)).await;
        assert_eq!(
            drained,
            vec![(
                request,
                ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(
                    "之前被误写入聊天内容）：".into()
                ))
            )]
        );
        assert!(previews.flush_all(&redactor, Some(&guard)).await.is_empty());
    }
}
