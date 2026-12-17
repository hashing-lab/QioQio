//! Browser-extension assisted research task broker (`ExtensionResearchBroker`).
//!
//! Coordinates bounded long-polling task claims from the paired MV3 browser extension
//! (`/api/extension/research/tasks/*`, scoped extension credentials only) and task
//! submissions from local Harness/Desktop clients (`/api/v1/research/*`, management auth).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot, watch};

pub use crate::research_guard::{
    ALLOWED_SERP_ENGINES, ALLOWED_WEB_AI_SITES, UrlGuardError, check_target_url,
    is_forbidden_web_ai_site, sanitize_text, sanitize_web_ai_sites,
};

/// Maximum age of the latest extension heartbeat to be considered online.
pub const HEARTBEAT_ONLINE_WINDOW_MS: u64 = 35_000;
/// Bounded long-poll duration range for `/api/extension/research/tasks/claim`.
pub const CLAIM_WAIT_MIN_MS: u64 = 100;
pub const CLAIM_WAIT_MAX_MS: u64 = 20_000;
pub const CLAIM_WAIT_DEFAULT_MS: u64 = 15_000;
/// Bounded end-to-end wait duration for `/api/v1/research/browser-tasks`.
pub const TASK_TIMEOUT_MIN_MS: u64 = 5_000;
pub const TASK_TIMEOUT_MAX_MS: u64 = 90_000;
pub const TASK_TIMEOUT_DEFAULT_MS: u64 = 45_000;
/// Maximum payload size accepted on `/api/extension/research/tasks/{task_id}/complete`.
pub const MAX_COMPLETE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const MAX_PENDING_TASKS: usize = 64;

/// HTTP response tuple produced by broker handlers for `control.rs`.
#[derive(Debug)]
pub struct BrokerHttpResponse {
    pub status: StatusCode,
    pub body: Value,
}

impl BrokerHttpResponse {
    fn new(status: StatusCode, body: Value) -> Self {
        Self { status, body }
    }
}

/// Extension online & capability snapshot (`GET /api/v1/research/extension-status`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionResearchStatus {
    pub paired: bool,
    pub online: bool,
    pub research_enabled: bool,
    pub last_heartbeat_ms: Option<u64>,
    pub active_web_ai_sites: Vec<String>,
    pub pending_tasks: usize,
    pub in_flight_tasks: usize,
}

/// Task descriptor returned to the browser extension from `/claim`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimedResearchTask {
    pub task_id: String,
    pub kind: String,
    pub query: Option<String>,
    pub engine: Option<String>,
    pub url: Option<String>,
    pub web_ai_site: Option<String>,
    pub max_results: u32,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResearchHit {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default, alias = "published_at", skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResearchCitation {
    #[serde(default)]
    pub title: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResearchChallenge {
    pub kind: String,
    pub url: String,
    #[serde(default, alias = "tab_id", skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<i64>,
}

/// Structured result delivered to `/api/v1/research/browser-tasks`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchTaskResult {
    pub task_id: String,
    pub status: String,
    pub kind: String,
    pub final_url: Option<String>,
    pub title: Option<String>,
    pub markdown: Option<String>,
    pub hits: Vec<ResearchHit>,
    pub citations: Vec<ResearchCitation>,
    pub web_ai_site: Option<String>,
    pub challenge: Option<ResearchChallenge>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitBrowserTaskRequest {
    #[serde(default, alias = "session_id")]
    pub session_id: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default, alias = "web_ai_site")]
    pub web_ai_site: Option<String>,
    #[serde(default, alias = "max_results")]
    pub max_results: Option<u32>,
    #[serde(default, alias = "timeout_ms")]
    pub timeout_ms: Option<u64>,
    #[serde(default, alias = "allowed_sensitive_domains")]
    pub allowed_sensitive_domains: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimResearchTaskRequest {
    #[serde(default, alias = "wait_ms")]
    pub wait_ms: Option<u64>,
    #[serde(default, alias = "research_enabled")]
    pub research_enabled: Option<bool>,
    #[serde(default, alias = "active_web_ai_sites")]
    pub active_web_ai_sites: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteResearchTaskRequest {
    pub status: String,
    #[serde(default, alias = "final_url")]
    pub final_url: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub markdown: Option<String>,
    #[serde(default)]
    pub hits: Vec<ResearchHit>,
    #[serde(default)]
    pub citations: Vec<ResearchCitation>,
    #[serde(default, alias = "web_ai_site")]
    pub web_ai_site: Option<String>,
    #[serde(default)]
    pub challenge: Option<ResearchChallenge>,
    #[serde(default)]
    pub error: Option<String>,
}

struct PendingEntry {
    task: ClaimedResearchTask,
    tx: oneshot::Sender<ResearchTaskResult>,
}

struct InFlightEntry {
    kind: String,
    web_ai_site: Option<String>,
    tx: oneshot::Sender<ResearchTaskResult>,
}

#[derive(Default)]
struct BrokerState {
    last_heartbeat_ms: Option<u64>,
    research_enabled: bool,
    active_web_ai_sites: Vec<String>,
    capabilities: Vec<String>,
    pending: VecDeque<PendingEntry>,
    in_flight: HashMap<String, InFlightEntry>,
}

/// In-memory task broker bridging `qioqiod` Control API and the browser extension.
pub struct ExtensionResearchBroker {
    state: Mutex<BrokerState>,
    notify: Notify,
}

impl Default for ExtensionResearchBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtensionResearchBroker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(BrokerState::default()),
            notify: Notify::new(),
        }
    }

    #[must_use]
    pub fn status(&self, paired: bool, now_ms: u64) -> ExtensionResearchStatus {
        let guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let online = guard
            .last_heartbeat_ms
            .is_some_and(|ts| now_ms.saturating_sub(ts) <= HEARTBEAT_ONLINE_WINDOW_MS);
        ExtensionResearchStatus {
            paired,
            online,
            research_enabled: guard.research_enabled,
            last_heartbeat_ms: guard.last_heartbeat_ms,
            active_web_ai_sites: if online { guard.active_web_ai_sites.clone() } else { Vec::new() },
            pending_tasks: guard.pending.len(),
            in_flight_tasks: guard.in_flight.len(),
        }
    }

    pub fn record_heartbeat(
        &self,
        now_ms: u64,
        research_enabled: bool,
        active_web_ai_sites: Vec<String>,
        capabilities: Vec<String>,
    ) {
        let clean_sites = sanitize_web_ai_sites(active_web_ai_sites);
        let clean_caps: Vec<String> = capabilities
            .into_iter()
            .map(|c| sanitize_text(&c, 64).trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty())
            .take(16)
            .collect();
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_heartbeat_ms = Some(now_ms);
        guard.research_enabled = research_enabled;
        guard.active_web_ai_sites = clean_sites;
        if !clean_caps.is_empty() {
            guard.capabilities = clean_caps;
        }
    }

    /// Long-poll for the next pending task up to `wait_ms` (`100..=20_000 ms`).
    pub async fn claim_task(
        &self,
        req: ClaimResearchTaskRequest,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> Option<ClaimedResearchTask> {
        let research_enabled = req.research_enabled.unwrap_or(true);
        self.record_heartbeat(
            crate::events::now_unix_ms(),
            research_enabled,
            req.active_web_ai_sites,
            req.capabilities,
        );
        if !research_enabled {
            return None;
        }

        let wait_ms = req
            .wait_ms
            .unwrap_or(CLAIM_WAIT_DEFAULT_MS)
            .clamp(CLAIM_WAIT_MIN_MS, CLAIM_WAIT_MAX_MS);
        let deadline = Instant::now() + Duration::from_millis(wait_ms);

        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if let Some(task) = self.pop_next_task() {
                return Some(task);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || *shutdown_rx.borrow() {
                self.touch_heartbeat(crate::events::now_unix_ms());
                return None;
            }
            tokio::select! {
                () = &mut notified => {}
                _ = tokio::time::sleep(remaining) => {
                    self.touch_heartbeat(crate::events::now_unix_ms());
                    return self.pop_next_task();
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return None;
                    }
                }
            }
        }
    }

    /// Complete an in-flight task with sanitized payload.
    pub fn complete_task(
        &self,
        task_id: &str,
        req: CompleteResearchTaskRequest,
    ) -> Result<(), (StatusCode, Value)> {
        self.touch_heartbeat(crate::events::now_unix_ms());
        let status = req.status.trim().to_ascii_lowercase();
        if !matches!(status.as_str(), "ok" | "human_action_required" | "blocked" | "error") {
            return Err((
                StatusCode::BAD_REQUEST,
                json!({ "code": "bad_request", "detail": "invalid completion status" }),
            ));
        }
        let entry = {
            let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.in_flight.remove(task_id)
        };
        let Some(entry) = entry else {
            return Err((
                StatusCode::NOT_FOUND,
                json!({ "code": "not_found", "detail": "research task not found or already completed" }),
            ));
        };
        let result = sanitize_completed_result(task_id, &entry, status, req);
        if serde_json::to_vec(&result).map_or(0, |v| v.len()) > MAX_COMPLETE_PAYLOAD_BYTES {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({ "code": "payload_too_large", "detail": "completed payload exceeds 4 MiB limit" }),
            ));
        }
        let _ = entry.tx.send(result);
        Ok(())
    }

    /// Submit a browser research task and wait for completion or fast-fail.
    pub async fn submit_task(
        self: &Arc<Self>,
        req: SubmitBrowserTaskRequest,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> BrokerHttpResponse {
        let task = match validate_submission(req) {
            Ok(task) => task,
            Err(resp) => return resp,
        };
        let now_ms = crate::events::now_unix_ms();
        let (tx, rx) = oneshot::channel();
        let (task_id, kind, timeout_ms) = (task.task_id.clone(), task.kind.clone(), task.timeout_ms);

        {
            let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let online = guard
                .last_heartbeat_ms
                .is_some_and(|ts| now_ms.saturating_sub(ts) <= HEARTBEAT_ONLINE_WINDOW_MS);
            if !online || !guard.research_enabled {
                return BrokerHttpResponse::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({
                        "code": "extension_offline",
                        "detail": "browser extension is offline or research assist is disabled",
                        "online": online,
                        "researchEnabled": guard.research_enabled,
                    }),
                );
            }
            if guard.pending.len() >= MAX_PENDING_TASKS {
                return BrokerHttpResponse::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({ "code": "broker_busy", "detail": "extension research queue is full" }),
                );
            }
            guard.pending.push_back(PendingEntry { task, tx });
        }
        self.notify.notify_one();

        let mut cleanup = TaskCleanupGuard { broker: Arc::clone(self), task_id: task_id.clone(), active: true };
        let wait_shutdown = async {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        };
        let wait_result = tokio::select! {
            res = tokio::time::timeout(Duration::from_millis(timeout_ms), rx) => Some(res),
            () = wait_shutdown => None,
        };

        match wait_result {
            Some(Ok(Ok(result))) => {
                cleanup.active = false;
                BrokerHttpResponse::new(StatusCode::OK, serde_json::to_value(result).unwrap_or_default())
            }
            Some(Ok(Err(_))) | None => BrokerHttpResponse::new(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({
                    "code": "extension_offline",
                    "taskId": task_id,
                    "status": "error",
                    "kind": kind,
                    "error": "browser research task cancelled before completion",
                }),
            ),
            Some(Err(_)) => BrokerHttpResponse::new(
                StatusCode::GATEWAY_TIMEOUT,
                json!({
                    "code": "task_timeout",
                    "taskId": task_id,
                    "status": "timeout",
                    "kind": kind,
                    "error": "browser research task timed out",
                }),
            ),
        }
    }

    fn pop_next_task(&self) -> Option<ClaimedResearchTask> {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.research_enabled {
            return None;
        }
        let pending = guard.pending.pop_front()?;
        let task = pending.task;
        guard.in_flight.insert(
            task.task_id.clone(),
            InFlightEntry { kind: task.kind.clone(), web_ai_site: task.web_ai_site.clone(), tx: pending.tx },
        );
        Some(task)
    }

    fn touch_heartbeat(&self, now_ms: u64) {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_heartbeat_ms = Some(now_ms);
    }

    fn cancel_task(&self, task_id: &str) {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.pending.retain(|entry| entry.task.task_id != task_id);
        guard.in_flight.remove(task_id);
    }
}

struct TaskCleanupGuard {
    broker: Arc<ExtensionResearchBroker>,
    task_id: String,
    active: bool,
}

impl Drop for TaskCleanupGuard {
    fn drop(&mut self) {
        if self.active {
            self.broker.cancel_task(&self.task_id);
        }
    }
}

fn bad_req(detail: impl Into<String>) -> BrokerHttpResponse {
    BrokerHttpResponse::new(
        StatusCode::BAD_REQUEST,
        json!({ "code": "bad_request", "detail": detail.into() }),
    )
}

fn validate_submission(req: SubmitBrowserTaskRequest) -> Result<ClaimedResearchTask, BrokerHttpResponse> {
    let kind = req.kind.trim().to_ascii_lowercase();
    if !matches!(kind.as_str(), "serp_search" | "page_extract" | "web_ai_query") {
        return Err(bad_req("kind must be one of serp_search, page_extract, web_ai_query"));
    }
    let query = req.query.map(|q| sanitize_text(&q, 4_096).trim().to_string()).filter(|q| !q.is_empty());
    let url = req.url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
    let engine = req.engine.map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty());
    let web_ai_site = req.web_ai_site.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());

    if let Some(ref target_url) = url
        && let Err(err) = check_target_url(target_url, &req.allowed_sensitive_domains)
    {
        return Err(url_guard_response(err));
    }
    if let Some(ref site) = web_ai_site {
        if is_forbidden_web_ai_site(site) {
            return Err(url_guard_response(UrlGuardError::Antigravity { domain: site.clone() }));
        }
        if !ALLOWED_WEB_AI_SITES.contains(&site.as_str()) {
            return Err(bad_req(format!("unsupported webAiSite: {site}")));
        }
    }

    let resolved_engine = match kind.as_str() {
        "serp_search" => {
            if query.is_none() {
                return Err(bad_req("serp_search requires non-empty query"));
            }
            let eng = engine.unwrap_or_else(|| "google".to_string());
            if !ALLOWED_SERP_ENGINES.contains(&eng.as_str()) {
                return Err(bad_req(format!("unsupported engine: {eng}")));
            }
            Some(eng)
        }
        "page_extract" => {
            if url.is_none() {
                return Err(bad_req("page_extract requires non-empty url"));
            }
            None
        }
        "web_ai_query" => {
            if query.is_none() || web_ai_site.is_none() {
                return Err(bad_req("web_ai_query requires non-empty query and webAiSite"));
            }
            None
        }
        _ => None,
    };

    let _ = req.session_id;
    Ok(ClaimedResearchTask {
        task_id: format!("rtask-{}", uuid::Uuid::new_v4().simple()),
        kind,
        query,
        engine: resolved_engine,
        url,
        web_ai_site,
        max_results: req.max_results.unwrap_or(10).clamp(1, 30),
        timeout_ms: req.timeout_ms.unwrap_or(TASK_TIMEOUT_DEFAULT_MS).clamp(TASK_TIMEOUT_MIN_MS, TASK_TIMEOUT_MAX_MS),
    })
}

fn url_guard_response(err: UrlGuardError) -> BrokerHttpResponse {
    match err {
        UrlGuardError::Antigravity { domain } => BrokerHttpResponse::new(
            StatusCode::FORBIDDEN,
            json!({ "code": "antigravity_forbidden", "domain": domain, "reason": "Antigravity is forbidden (QioQio 不支持滥用)", "requiresApproval": false }),
        ),
        UrlGuardError::HardBlocked { domain, reason } => BrokerHttpResponse::new(
            StatusCode::FORBIDDEN,
            json!({ "code": "blocked_url", "domain": domain, "reason": reason, "requiresApproval": false }),
        ),
        UrlGuardError::SensitiveDomain { domain, reason } => BrokerHttpResponse::new(
            StatusCode::FORBIDDEN,
            json!({ "code": "sensitive_domain_blocked", "domain": domain, "reason": reason, "requiresApproval": true }),
        ),
    }
}

fn sanitize_completed_result(
    task_id: &str,
    entry: &InFlightEntry,
    status: String,
    req: CompleteResearchTaskRequest,
) -> ResearchTaskResult {
    ResearchTaskResult {
        task_id: task_id.to_string(),
        status,
        kind: entry.kind.clone(),
        final_url: req.final_url.map(|u| sanitize_text(&u, 4_096)),
        title: req.title.map(|t| sanitize_text(&t, 1_024)),
        markdown: req.markdown.map(|m| sanitize_text(&m, MAX_COMPLETE_PAYLOAD_BYTES)),
        hits: req
            .hits
            .into_iter()
            .take(50)
            .map(|h| ResearchHit {
                title: sanitize_text(&h.title, 1_024),
                url: sanitize_text(&h.url, 4_096),
                snippet: sanitize_text(&h.snippet, 4_096),
                published_at: h.published_at.map(|p| sanitize_text(&p, 128)),
            })
            .collect(),
        citations: req
            .citations
            .into_iter()
            .take(100)
            .map(|c| ResearchCitation {
                title: sanitize_text(&c.title, 1_024),
                url: sanitize_text(&c.url, 4_096),
                snippet: c.snippet.map(|s| sanitize_text(&s, 2_048)),
            })
            .collect(),
        web_ai_site: req
            .web_ai_site
            .or_else(|| entry.web_ai_site.clone())
            .map(|s| sanitize_text(&s, 64))
            .filter(|s| !s.is_empty() && !is_forbidden_web_ai_site(s)),
        challenge: req.challenge.map(|ch| ResearchChallenge {
            kind: sanitize_text(&ch.kind, 64),
            url: sanitize_text(&ch.url, 4_096),
            tab_id: ch.tab_id,
        }),
        error: req.error.map(|e| sanitize_text(&e, 2_048)),
    }
}

/// Handler helper for `GET /api/v1/research/extension-status`.
#[must_use]
pub fn handle_extension_status(rt: &Arc<crate::supervisor::DaemonRuntime>) -> BrokerHttpResponse {
    let now_ms = crate::events::now_unix_ms();
    let paired = rt.extension_pairing.has_active_credentials(now_ms);
    let status = rt.research_broker.status(paired, now_ms);
    BrokerHttpResponse::new(StatusCode::OK, serde_json::to_value(status).unwrap_or_default())
}

/// Handler helper for `POST /api/v1/research/browser-tasks`.
pub async fn handle_submit_browser_task(
    rt: &Arc<crate::supervisor::DaemonRuntime>,
    body: Option<Value>,
) -> BrokerHttpResponse {
    let Some(body) = body else {
        return bad_req("missing JSON body");
    };
    let req: SubmitBrowserTaskRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_req(format!("invalid browser task payload: {err}")),
    };
    rt.research_broker.submit_task(req, rt.shutdown_tx.subscribe()).await
}

/// Handler helper for `POST /api/extension/research/tasks/claim`.
pub async fn handle_claim_task(
    rt: &Arc<crate::supervisor::DaemonRuntime>,
    has_valid_extension_origin: bool,
    body: Option<Value>,
) -> BrokerHttpResponse {
    if !has_valid_extension_origin {
        return BrokerHttpResponse::new(
            StatusCode::FORBIDDEN,
            json!({ "code": "bad_request", "detail": "extension research claim requires valid browser extension origin" }),
        );
    }
    let req: ClaimResearchTaskRequest = match body {
        Some(v) => match serde_json::from_value(v) {
            Ok(parsed) => parsed,
            Err(err) => return bad_req(format!("invalid claim payload: {err}")),
        },
        None => ClaimResearchTaskRequest::default(),
    };
    let task = rt.research_broker.claim_task(req, rt.shutdown_tx.subscribe()).await;
    BrokerHttpResponse::new(StatusCode::OK, json!({ "task": task }))
}

/// Handler helper for `POST /api/extension/research/tasks/{task_id}/complete`.
#[must_use]
pub fn handle_complete_task(
    rt: &Arc<crate::supervisor::DaemonRuntime>,
    has_valid_extension_origin: bool,
    task_id: &str,
    body: Option<Value>,
) -> BrokerHttpResponse {
    if !has_valid_extension_origin {
        return BrokerHttpResponse::new(
            StatusCode::FORBIDDEN,
            json!({ "code": "bad_request", "detail": "extension research complete requires valid browser extension origin" }),
        );
    }
    let Some(body) = body else {
        return bad_req("missing JSON body");
    };
    let req: CompleteResearchTaskRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => return bad_req(format!("invalid complete payload: {err}")),
    };
    match rt.research_broker.complete_task(task_id, req) {
        Ok(()) => BrokerHttpResponse::new(StatusCode::OK, json!({ "ok": true, "taskId": task_id })),
        Err((status, body)) => BrokerHttpResponse::new(status, body),
    }
}
