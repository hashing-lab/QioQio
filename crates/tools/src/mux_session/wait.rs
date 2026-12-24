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
        self.wait_for_session(id, pattern, is_regex, timeout_ms, None)
            .await
    }

    pub async fn wait_for_session(
        &self,
        id: &str,
        pattern: &str,
        is_regex: bool,
        timeout_ms: u64,
        owner_session: Option<&str>,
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

        // Enforce ownership before attempting rmux native wait.
        let initial = self.capture_pane_for_session(id, None, owner_session).await?;
        if matches_pattern(&initial, pattern, compiled.as_ref()) {
            return Ok(initial);
        }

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
            if let Some(Some(exit_code)) = self.builtin_exit_state(id, owner_session).await {
                // Brief drain so any trailing output produced right before exit is captured.
                tokio::time::sleep(Duration::from_millis(50)).await;
                let final_text = self.capture_pane_for_session(id, None, owner_session).await?;
                if matches_pattern(&final_text, pattern, compiled.as_ref()) {
                    return Ok(final_text);
                }
                let tail: String = final_text
                    .lines()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n");
                return Err(ToolError::Conflict {
                    tool: "mux_session".to_owned(),
                    message: format!(
                        "session '{id}' exited (exit={exit_code}) before matching pattern '{pattern}'; tail:\n{tail}"
                    ),
                });
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(ToolError::Timeout {
                    tool: "mux_session".to_owned(),
                    timeout_ms,
                });
            }
            let remaining = deadline.saturating_duration_since(now);
            let sleep_dur = Duration::from_millis(delay_ms).min(remaining);
            tokio::time::sleep(sleep_dur).await;
            delay_ms = (delay_ms * 3 / 2).clamp(POLL_START_MS, POLL_MAX_MS);

            let text = self.capture_pane_for_session(id, None, owner_session).await?;
            if matches_pattern(&text, pattern, compiled.as_ref()) {
                return Ok(text);
            }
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
