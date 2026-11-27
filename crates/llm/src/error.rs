use qioqio_core::CoreError;

fn extract_http_status_code(err: &genai::Error) -> Option<u16> {
    if let Some(status) = err.status() {
        return Some(status.as_u16());
    }
    if let genai::Error::WebStream { error, cause, .. } = err {
        if let Some(inner) = error.downcast_ref::<genai::Error>()
            && let Some(status) = inner.status()
        {
            return Some(status.as_u16());
        }
        if let Some(status_line) = cause.lines().find_map(|line| line.strip_prefix("Status:"))
            && let Some(code_str) = status_line.split_whitespace().next()
            && let Ok(code) = code_str.parse::<u16>()
        {
            return Some(code);
        }
    }
    None
}

/// Classifies and converts a `genai::Error` into `CoreError::Model` without leaking
/// any `genai` types across the `qioqio-llm` crate boundary.
pub(crate) fn map_genai_error(err: genai::Error) -> CoreError {
    if let Some(code) = extract_http_status_code(&err) {
        return match code {
            429 => CoreError::Model(format!("[transient:429] rate limited: {err}")),
            408 => CoreError::Model(format!("[transient:timeout] request timeout (408): {err}")),
            500..=599 => CoreError::Model(format!("[transient:{code}] upstream server error: {err}")),
            400..=499 => CoreError::Model(format!("[permanent:{code}] client error: {err}")),
            _ => CoreError::Model(format!("http status {code}: {err}")),
        };
    }

    match &err {
        genai::Error::WebModelCall { webc_error, .. }
        | genai::Error::WebAdapterCall { webc_error, .. } => {
            let msg = webc_error.to_string();
            let lower = msg.to_ascii_lowercase();
            if lower.contains("timed out") || lower.contains("timeout") {
                CoreError::Model(format!("[transient:timeout] {err}"))
            } else {
                CoreError::Model(format!("[transient:network] {err}"))
            }
        }
        genai::Error::WebStream { cause, .. } => {
            let lower = cause.to_ascii_lowercase();
            if lower.contains("timed out") || lower.contains("timeout") {
                CoreError::Model(format!("[transient:timeout] {err}"))
            } else {
                CoreError::Model(format!("[transient:network] {err}"))
            }
        }
        genai::Error::NoChatResponse { .. } => {
            CoreError::Model(format!("[transient:empty] {err}"))
        }
        genai::Error::RequiresApiKey { .. }
        | genai::Error::NoAuthResolver { .. }
        | genai::Error::NoAuthData { .. }
        | genai::Error::ChatReqHasNoMessages { .. }
        | genai::Error::LastChatMessageIsNotUser { .. }
        | genai::Error::MessageRoleNotSupported { .. }
        | genai::Error::MessageContentTypeNotSupported { .. }
        | genai::Error::AdapterNotSupported { .. }
        | genai::Error::AdapterKindMismatch { .. }
        | genai::Error::Resolver { .. }
        | genai::Error::ModelMapperFailed { .. } => {
            CoreError::Model(format!("[permanent:client] {err}"))
        }
        _ => CoreError::Model(err.to_string()),
    }
}
