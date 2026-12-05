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

    pub(super) async fn redact(
        &mut self,
        request_id: &EventId,
        update: ModelStreamUpdate,
        redactor: &SecretRedactor,
        safety_redactor: Option<&Redactor>,
    ) -> Option<ModelStreamUpdate> {
        let ModelStreamUpdate::Delta(delta) = update else {
            self.requests.remove(request_id);
            return Some(update);
        };
        if !redactor.is_enabled() && safety_redactor.is_none() {
            return Some(ModelStreamUpdate::Delta(delta));
        }

        let preview = self.requests.entry(request_id.clone()).or_default();
        let delta = match delta {
            LlmStreamChunk::TextDelta(text) => {
                let safe = redact_increment(&mut preview.text, &text, redactor)?;
                LlmStreamChunk::TextDelta(redact_with_safety_guard(safe, safety_redactor).await)
            }
            LlmStreamChunk::ReasoningDelta(text) => {
                let safe = redact_increment(&mut preview.reasoning, &text, redactor)?;
                LlmStreamChunk::ReasoningDelta(
                    redact_with_safety_guard(safe, safety_redactor).await,
                )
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
                LlmStreamChunk::ToolCallDelta {
                    index,
                    call_id,
                    name,
                    arguments_delta: String::new(),
                }
            }
            LlmStreamChunk::Done(_) => return None,
        };
        Some(ModelStreamUpdate::Delta(delta))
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
                Some(ModelStreamUpdate::Delta(LlmStreamChunk::TextDelta(
                    expected.to_owned()
                )))
            );
        }
    }
}
