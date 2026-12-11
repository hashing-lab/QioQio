//! Unified `wait_for` action support: substring or regex patterns with a
//! bounded deadline. The rmux SDK backend uses its native daemon-armed wait
//! stream for substring patterns; every other backend (and regex patterns)
//! polls `capture_pane` with bounded exponential backoff.

use std::time::Duration;

use crate::error::{ToolError, ToolsResult};

use super::{MuxBackendKind, MuxSessionManager};

pub(super) const MAX_WAIT_FOR_MS: u64 = 60_000;
const POLL_START_MS: u64 = 25;
const POLL_MAX_MS: u64 = 200;

fn compile_regex(pattern: &str) -> ToolsResult<regex::Regex> {
    regex::Regex::new(pattern).map_err(|err| ToolError::InvalidInput {
        tool: "mux_session".to_owned(),
        message: format!("invalid wait_for regex '{pattern}': {err}"),
    })
}

fn matches_pattern(text: &str, pattern: &str, regex: Option<&regex::Regex>) -> bool {
    match regex {
        Some(re) => re.is_match(text),
        None => text.contains(pattern),
    }
}

impl MuxSessionManager {
    /// Waits until the pane text of `id` contains `pattern` (substring unless
    /// `is_regex`) or the deadline passes. Returns the pane snapshot that
    /// satisfied the pattern.
    pub async fn wait_for(
        &self,
        id: &str,
        pattern: &str,
        is_regex: bool,
        timeout_ms: u64,
    ) -> ToolsResult<String> {
        if pattern.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "mux_session".to_owned(),
                message: "wait_for pattern must not be empty".to_owned(),
            });
        }
        let timeout_ms = timeout_ms.clamp(50, MAX_WAIT_FOR_MS);
        let compiled = is_regex.then(|| compile_regex(pattern)).transpose()?;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);

        // rmux SDK native wait stream for plain substrings: the daemon arms
        // the wait server-side instead of us polling snapshots (skip for builtin bg_* sessions).
        if self.backend_kind() == MuxBackendKind::Rmux
            && !is_regex
            && !self.has_builtin_session(id).await
            && let Some(text) = self.rmux_native_wait(id, pattern, deadline).await?
        {
            return Ok(text);
        }

        let mut delay_ms = POLL_START_MS;
        loop {
            let text = self.capture_pane(id, None).await?;
            if matches_pattern(&text, pattern, compiled.as_ref()) {
                return Ok(text);
            }
            let now = tokio::time::Instant::now();
            if now + Duration::from_millis(delay_ms) >= deadline {
                return Err(ToolError::Timeout {
                    tool: "mux_session".to_owned(),
                    timeout_ms,
                });
            }
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            delay_ms = (delay_ms * 3 / 2).clamp(POLL_START_MS, POLL_MAX_MS);
        }
    }

    /// Best-effort native rmux wait: returns `Some(text)` on success, `None`
    /// when the native stream is unavailable so the caller falls back to
    /// polling.
    async fn rmux_native_wait(
        &self,
        id: &str,
        pattern: &str,
        deadline: tokio::time::Instant,
    ) -> ToolsResult<Option<String>> {
        let Some(backend) = self.rmux_backend() else {
            return Ok(None);
        };
        let name = match rmux_sdk::SessionName::new(id.to_owned()) {
            Ok(name) => name,
            Err(_) => return Ok(None),
        };
        let facade = match backend.sdk_facade().await {
            Ok(facade) => facade,
            Err(_) => return Ok(None),
        };
        let session = match facade.session(name).await {
            Ok(session) => session,
            Err(_) => return Ok(None),
        };
        let pane = session.pane(0, 0);
        let wait = pane.wait_for_text(pattern);
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, wait).await {
            Ok(Ok(())) => {
                let text = self.capture_pane(id, None).await.unwrap_or_default();
                Ok(Some(text))
            }
            Ok(Err(_)) | Err(_) => Ok(None),
        }
    }
}
