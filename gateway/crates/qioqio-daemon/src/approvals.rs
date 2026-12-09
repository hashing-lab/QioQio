//! 轻量能力审批（Ask）协调器：管理等待用户批准的工具/Skill 调用、超时、撤销联动与不可变版本校验。
//!
//! 安全边界：
//! - 严禁将 `Ask` 隐式视为 `Allow`；
//! - 若无交互审批通道（`ApprovalMode::FailClosed`，或 `ApprovalMode::Auto` 且无活跃 SSE 订阅者），
//!   一律安全拒绝（`approval_required`），绝不放行、绝不挂死；
//! - 审批通过仅代表用户同意当时的请求版本与策略，执行前必须在准入锁内二次核验策略未降级、能力未禁用且版本未替换；
//! - 超时、取消、Daemon 关机或能力禁用立即终止等待中的审批请求。

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_contract::{RuntimeEventScope, RuntimeEventSource};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use crate::capabilities::CapabilityStore;
use crate::events::{EventBus, now_unix_ms};

pub const DEFAULT_APPROVAL_TIMEOUT_MS: u64 = 60_000;
const MAX_RECENT_APPROVALS: usize = 64;
const MAX_ARGS_SUMMARY_CHARS: usize = 1_400;

/// 审批等待模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalMode {
    /// 不等待交互审批，直接安全拒绝（适用离线或无交互路径）。
    FailClosed,
    /// 若 `EventBus` 有活跃前端 SSE 订阅者则等待审批，否则立即安全拒绝。
    Auto { timeout: Duration },
    /// 显式等待用户或测试审批决定（带硬超时上界）。
    WaitForDecision { timeout: Duration },
}

impl Default for ApprovalMode {
    fn default() -> Self {
        Self::Auto {
            timeout: Duration::from_millis(DEFAULT_APPROVAL_TIMEOUT_MS),
        }
    }
}

/// 用户对单条审批请求的决定类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionKind {
    AllowOnce,
    AllowSession,
    AllowPersist,
    DenyOnce,
    DenyPersist,
}

/// 审批记录终态/现态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    ApprovedOnce,
    ApprovedSession,
    ApprovedPersist,
    DeniedOnce,
    DeniedPersist,
    TimedOut,
    Cancelled,
    Invalidated,
}

impl ApprovalStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::ApprovedOnce => "approved_once",
            Self::ApprovedSession => "approved_session",
            Self::ApprovedPersist => "approved_persist",
            Self::DeniedOnce => "denied_once",
            Self::DeniedPersist => "denied_persist",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::Invalidated => "invalidated",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalRecord {
    pub approval_id: String,
    pub capability_kind: String,
    pub capability_id: String,
    pub capability_name: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_mcp_id: Option<String>,
    pub capability_version: String,
    pub revision_at_request: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub arguments_summary: String,
    pub side_effects_hint: String,
    pub status: ApprovalStatus,
    pub created_at: u64,
    pub expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalsSnapshot {
    pub pending: Vec<PendingApprovalRecord>,
    pub recent: Vec<PendingApprovalRecord>,
}

#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    pub capability_kind: String,
    pub capability_id: String,
    pub capability_name: String,
    pub source: String,
    pub parent_mcp_id: Option<String>,
    pub capability_version: String,
    pub revision_at_request: u64,
    pub agent_id: Option<String>,
    pub site_domain: Option<String>,
    pub session_id: Option<String>,
    pub arguments_summary: String,
    pub side_effects_hint: String,
}

#[derive(Debug, Clone)]
pub struct ApprovalOutcome {
    pub approval_id: String,
    pub decision: ApprovalDecisionKind,
    pub requested_version: String,
    pub requested_revision: u64,
}

#[derive(Debug, Clone)]
pub struct ApprovalRejection {
    pub approval_id: Option<String>,
    pub status: ApprovalStatus,
    pub message: String,
}

struct PendingEntry {
    record: PendingApprovalRecord,
    tx: Option<oneshot::Sender<ApprovalDecisionKind>>,
    cancel_tx: watch::Sender<(bool, ApprovalStatus, String)>,
}

#[derive(Default)]
struct ApprovalsInner {
    pending: BTreeMap<String, PendingEntry>,
    recent: VecDeque<PendingApprovalRecord>,
}

impl ApprovalsInner {
    fn push_recent(&mut self, record: PendingApprovalRecord) {
        self.recent.push_front(record);
        while self.recent.len() > MAX_RECENT_APPROVALS {
            self.recent.pop_back();
        }
    }
}

/// 统一 `Ask` 权限审批管理器。
pub struct ApprovalManager {
    capabilities: Arc<CapabilityStore>,
    bus: Arc<EventBus>,
    inner: Mutex<ApprovalsInner>,
    seq: AtomicU64,
}

struct PendingDropGuard<'a> {
    mgr: &'a ApprovalManager,
    approval_id: String,
    disarmed: bool,
}

impl Drop for PendingDropGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = self.mgr.finalize_pending(
                &self.approval_id,
                ApprovalStatus::Cancelled,
                Some("approval caller dropped or disconnected".into()),
            );
        }
    }
}

impl ApprovalManager {
    #[must_use]
    pub fn new(capabilities: Arc<CapabilityStore>, bus: Arc<EventBus>) -> Arc<Self> {
        Arc::new(Self {
            capabilities,
            bus,
            inner: Mutex::new(ApprovalsInner::default()),
            seq: AtomicU64::new(1),
        })
    }

    #[must_use]
    pub fn snapshot(&self) -> ApprovalsSnapshot {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ApprovalsSnapshot {
            pending: guard.pending.values().map(|e| e.record.clone()).collect(),
            recent: guard.recent.iter().cloned().collect(),
        }
    }

    /// 发起或裁决一条 `Ask` 审批请求。
    ///
    /// # Errors
    /// 当无交互端、拒绝、超时、请求被取消或能力中途被禁用时返回明确 [`ApprovalRejection`]。
    pub async fn request_approval(
        &self,
        req: ApprovalRequest,
        mut external_cancel: Option<watch::Receiver<bool>>,
        mode: ApprovalMode,
    ) -> Result<ApprovalOutcome, ApprovalRejection> {
        let timeout = match mode {
            ApprovalMode::FailClosed => {
                return Err(self.reject_fail_closed(&req, "approval_required: offline or fail-closed path refuses Ask capability without interactive consent"));
            }
            ApprovalMode::Auto { timeout } => {
                if self.bus.subscriber_count() == 0 {
                    return Err(self.reject_fail_closed(&req, "approval_required: no interactive approval client online for Ask capability"));
                }
                timeout
            }
            ApprovalMode::WaitForDecision { timeout } => timeout,
        };

        let approval_id = format!("apr-{}", self.seq.fetch_add(1, Ordering::Relaxed));
        let now_ms = now_unix_ms();
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(DEFAULT_APPROVAL_TIMEOUT_MS);
        let record = PendingApprovalRecord {
            approval_id: approval_id.clone(),
            capability_kind: req.capability_kind.clone(),
            capability_id: req.capability_id.clone(),
            capability_name: req.capability_name.clone(),
            source: req.source.clone(),
            parent_mcp_id: req.parent_mcp_id.clone(),
            capability_version: req.capability_version.clone(),
            revision_at_request: req.revision_at_request,
            agent_id: req.agent_id.clone(),
            site_domain: req.site_domain.clone(),
            session_id: req.session_id.clone(),
            arguments_summary: req.arguments_summary.clone(),
            side_effects_hint: req.side_effects_hint.clone(),
            status: ApprovalStatus::Pending,
            created_at: now_ms,
            expires_at: now_ms.saturating_add(timeout_ms),
            decided_at: None,
            decision_reason: None,
        };

        let (tx, rx) = oneshot::channel::<ApprovalDecisionKind>();
        let (cancel_tx, mut rev_rx) =
            watch::channel((false, ApprovalStatus::Pending, String::new()));

        {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.pending.insert(
                approval_id.clone(),
                PendingEntry {
                    record: record.clone(),
                    tx: Some(tx),
                    cancel_tx,
                },
            );
        }

        self.bus.publish(
            "capability.approval_requested",
            RuntimeEventSource::Control,
            RuntimeEventScope::System,
            serde_json::to_value(&record).unwrap_or_else(|_| json!({ "approvalId": approval_id })),
        );

        let mut drop_guard = PendingDropGuard {
            mgr: self,
            approval_id: approval_id.clone(),
            disarmed: false,
        };

        let outcome = tokio::select! {
            res = rx => {
                drop_guard.disarmed = true;
                match res {
                    Ok(decision) => match decision {
                        ApprovalDecisionKind::AllowOnce
                        | ApprovalDecisionKind::AllowSession
                        | ApprovalDecisionKind::AllowPersist => {
                            Ok(ApprovalOutcome {
                                approval_id: approval_id.clone(),
                                decision,
                                requested_version: req.capability_version,
                                requested_revision: req.revision_at_request,
                            })
                        }
                        ApprovalDecisionKind::DenyOnce | ApprovalDecisionKind::DenyPersist => {
                            let status = if decision == ApprovalDecisionKind::DenyPersist {
                                ApprovalStatus::DeniedPersist
                            } else {
                                ApprovalStatus::DeniedOnce
                            };
                            Err(ApprovalRejection {
                                approval_id: Some(approval_id),
                                status,
                                message: format!("approval denied by user for '{}' ({})", req.capability_name, req.capability_id),
                            })
                        }
                    }
                    Err(_) => {
                        let resolved = self.finalize_pending(
                            &approval_id,
                            ApprovalStatus::Cancelled,
                            Some("approval channel closed".into()),
                        );
                        let (status, reason) = resolved
                            .map(|r| (r.status, r.decision_reason.unwrap_or_default()))
                            .unwrap_or((ApprovalStatus::Cancelled, "approval cancelled".into()));
                        Err(ApprovalRejection {
                            approval_id: Some(approval_id),
                            status,
                            message: reason,
                        })
                    }
                }
            }
            _ = async {
                loop {
                    if rev_rx.borrow().0 {
                        break;
                    }
                    if rev_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            } => {
                drop_guard.disarmed = true;
                let (_, st, reason) = rev_rx.borrow().clone();
                Err(ApprovalRejection {
                    approval_id: Some(approval_id),
                    status: st,
                    message: if reason.is_empty() {
                        "approval cancelled or invalidated".into()
                    } else {
                        reason
                    },
                })
            }
            _ = async {
                match &mut external_cancel {
                    Some(ext) => loop {
                        if *ext.borrow() {
                            break;
                        }
                        if ext.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    },
                    None => std::future::pending::<()>().await,
                }
            } => {
                drop_guard.disarmed = true;
                let _ = self.finalize_pending(
                    &approval_id,
                    ApprovalStatus::Cancelled,
                    Some("caller cancelled request while awaiting approval".into()),
                );
                Err(ApprovalRejection {
                    approval_id: Some(approval_id),
                    status: ApprovalStatus::Cancelled,
                    message: "approval cancelled by caller".into(),
                })
            }
            () = tokio::time::sleep(timeout) => {
                drop_guard.disarmed = true;
                let _ = self.finalize_pending(
                    &approval_id,
                    ApprovalStatus::TimedOut,
                    Some(format!("approval timed out after {} ms", timeout.as_millis())),
                );
                Err(ApprovalRejection {
                    approval_id: Some(approval_id),
                    status: ApprovalStatus::TimedOut,
                    message: format!("approval timed out for '{}'", req.capability_name),
                })
            }
        };

        outcome
    }

    /// 人工交互裁决指定 Pending 审批。
    ///
    /// # Errors
    /// 审批 ID 不存在或已经不在等待态时返回错误。
    pub fn decide(
        &self,
        approval_id: &str,
        decision: ApprovalDecisionKind,
        reason: Option<String>,
    ) -> Result<PendingApprovalRecord, String> {
        let mut entry = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut removed = guard
                .pending
                .remove(approval_id)
                .ok_or_else(|| format!("approval '{approval_id}' is not pending"))?;
            let status = match decision {
                ApprovalDecisionKind::AllowOnce => ApprovalStatus::ApprovedOnce,
                ApprovalDecisionKind::AllowSession => ApprovalStatus::ApprovedSession,
                ApprovalDecisionKind::AllowPersist => ApprovalStatus::ApprovedPersist,
                ApprovalDecisionKind::DenyOnce => ApprovalStatus::DeniedOnce,
                ApprovalDecisionKind::DenyPersist => ApprovalStatus::DeniedPersist,
            };
            removed.record.status = status;
            removed.record.decided_at = Some(now_unix_ms());
            removed.record.decision_reason = reason;
            guard.push_recent(removed.record.clone());
            removed
        };

        if entry.record.capability_kind == "workspace_root" {
            if decision == ApprovalDecisionKind::AllowPersist {
                let _ = self
                    .capabilities
                    .add_workspace_root(&entry.record.capability_id, now_unix_ms());
            }
        } else if matches!(
            decision,
            ApprovalDecisionKind::AllowPersist | ApprovalDecisionKind::DenyPersist
        ) {
            let mode_str = if decision == ApprovalDecisionKind::AllowPersist {
                "always_allow"
            } else {
                "deny"
            };
            let _ = self.capabilities.set_policy_decision(
                &entry.record.capability_kind,
                &entry.record.capability_id,
                mode_str,
                now_unix_ms(),
            );
        }

        if let Some(tx) = entry.tx.take() {
            let _ = tx.send(decision);
        }
        self.publish_resolved(&entry.record);
        Ok(entry.record)
    }

    /// 取消单条等待中的审批。
    ///
    /// # Errors
    /// 审批 ID 不存在或已结束时返回错误。
    pub fn cancel(&self, approval_id: &str, reason: &str) -> Result<PendingApprovalRecord, String> {
        self.finalize_pending(
            approval_id,
            ApprovalStatus::Cancelled,
            Some(reason.to_string()),
        )
        .ok_or_else(|| format!("approval '{approval_id}' is not pending"))
    }

    /// 能力被禁用/撤销/版本变更时，取消所有匹配的等待审批，阻止过期审批放行执行。
    pub fn invalidate_or_cancel_matching(
        &self,
        target_id: &str,
        status: ApprovalStatus,
        reason: &str,
    ) -> usize {
        let affected_ids: Vec<String> = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .pending
                .values()
                .filter(|e| {
                    e.record.capability_id == target_id
                        || e.record.capability_name == target_id
                        || e.record.parent_mcp_id.as_deref() == Some(target_id)
                })
                .map(|e| e.record.approval_id.clone())
                .collect()
        };
        let mut count = 0usize;
        for id in affected_ids {
            if self
                .finalize_pending(&id, status, Some(reason.to_string()))
                .is_some()
            {
                count += 1;
            }
        }
        count
    }

    /// 针对策略大范围变更（或全局关闭），使匹配谓词的等待中审批全部作废。
    pub fn cancel_where<F>(&self, status: ApprovalStatus, reason: &str, pred: F) -> usize
    where
        F: Fn(&PendingApprovalRecord) -> bool,
    {
        let affected_ids: Vec<String> = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .pending
                .values()
                .filter(|e| pred(&e.record))
                .map(|e| e.record.approval_id.clone())
                .collect()
        };
        let mut count = 0usize;
        for id in affected_ids {
            if self
                .finalize_pending(&id, status, Some(reason.to_string()))
                .is_some()
            {
                count += 1;
            }
        }
        count
    }

    /// 守护进程关机时取消所有等待中的审批。
    pub fn cancel_all(&self, reason: &str) -> usize {
        self.cancel_where(ApprovalStatus::Cancelled, reason, |_| true)
    }

    /// 停止指定会话的所有等待中审批。
    pub fn cancel_for_session(&self, session_id: &str, reason: &str) -> usize {
        self.cancel_where(ApprovalStatus::Cancelled, reason, |rec| {
            rec.session_id.as_deref() == Some(session_id)
        })
    }

    /// 审批返回后二次准入检查失败（版本变化/能力已被禁用）时，将记录更新为 `Invalidated`。
    pub fn mark_post_approval_invalidated(&self, approval_id: &str, reason: &str) {
        let updated = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(rec) = guard
                .recent
                .iter_mut()
                .find(|r| r.approval_id == approval_id)
            {
                rec.status = ApprovalStatus::Invalidated;
                rec.decision_reason = Some(reason.to_string());
                rec.decided_at = Some(now_unix_ms());
                Some(rec.clone())
            } else {
                None
            }
        };
        if let Some(rec) = updated {
            self.publish_resolved(&rec);
        }
    }

    fn reject_fail_closed(&self, req: &ApprovalRequest, msg: &str) -> ApprovalRejection {
        let approval_id = format!("apr-{}", self.seq.fetch_add(1, Ordering::Relaxed));
        let now_ms = now_unix_ms();
        let rec = PendingApprovalRecord {
            approval_id: approval_id.clone(),
            capability_kind: req.capability_kind.clone(),
            capability_id: req.capability_id.clone(),
            capability_name: req.capability_name.clone(),
            source: req.source.clone(),
            parent_mcp_id: req.parent_mcp_id.clone(),
            capability_version: req.capability_version.clone(),
            revision_at_request: req.revision_at_request,
            agent_id: req.agent_id.clone(),
            site_domain: req.site_domain.clone(),
            session_id: req.session_id.clone(),
            arguments_summary: req.arguments_summary.clone(),
            side_effects_hint: req.side_effects_hint.clone(),
            status: ApprovalStatus::DeniedOnce,
            created_at: now_ms,
            expires_at: now_ms,
            decided_at: Some(now_ms),
            decision_reason: Some(msg.to_string()),
        };
        {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.push_recent(rec.clone());
        }
        self.publish_resolved(&rec);
        ApprovalRejection {
            approval_id: Some(approval_id),
            status: ApprovalStatus::DeniedOnce,
            message: msg.to_string(),
        }
    }

    fn finalize_pending(
        &self,
        approval_id: &str,
        status: ApprovalStatus,
        reason: Option<String>,
    ) -> Option<PendingApprovalRecord> {
        let entry = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut removed = guard.pending.remove(approval_id)?;
            removed.record.status = status;
            removed.record.decided_at = Some(now_unix_ms());
            if reason.is_some() {
                removed.record.decision_reason = reason.clone();
            }
            guard.push_recent(removed.record.clone());
            removed
        };
        let _ = entry
            .cancel_tx
            .send((true, status, reason.unwrap_or_default()));
        self.publish_resolved(&entry.record);
        Some(entry.record)
    }

    fn publish_resolved(&self, record: &PendingApprovalRecord) {
        self.bus.publish(
            "capability.approval_resolved",
            RuntimeEventSource::Control,
            RuntimeEventScope::System,
            serde_json::to_value(record)
                .unwrap_or_else(|_| json!({ "approvalId": record.approval_id })),
        );
    }
}

/// 对传入参数做敏感字段脱敏并按 UTF-8 字符边界截断摘要。
#[must_use]
pub fn summarize_args(args: &Value) -> String {
    let sanitized = redact_json_secrets(args);
    let raw = serde_json::to_string(&sanitized).unwrap_or_else(|_| "{}".into());
    if raw.chars().count() <= MAX_ARGS_SUMMARY_CHARS {
        return raw;
    }
    let mut prefix: String = raw.chars().take(MAX_ARGS_SUMMARY_CHARS).collect();
    prefix.push_str("...");
    prefix
}

#[must_use]
pub fn side_effects_hint_for_tool(origin: &str, read_only: bool, name: &str) -> String {
    if origin == "mcp" || origin == "external" {
        return format!(
            "External MCP tool '{}' executes outside QioQio and may have non-rollbackable side effects",
            name
        );
    }
    if origin == "plugin" {
        return format!(
            "Plugin executable tool '{}' may perform plugin-defined actions",
            name
        );
    }
    match name {
        "qioqio.shell.exec" => "将在工作区白名单目录内执行本机 Shell 命令（可能修改文件或进程状态）".into(),
        "qioqio.fs.edit_file" => "将在工作区白名单目录内原子修改目标文件内容".into(),
        "qioqio.fs.write_file" => "将在工作区白名单目录内新建或覆写文件".into(),
        "qioqio.clipboard.read" => "将读取本机剪贴板当前内容（可能包含敏感文本）".into(),
        "qioqio.clipboard.write" => "将覆盖本机剪贴板当前内容".into(),
        "qioqio.http.local_request" => "将向本机回环开发端口（127.0.0.1 / localhost）发送 HTTP 请求".into(),
        "qioqio.schedule.manage" => "将查询或修改 qioqiod 持久化的定时/周期调度任务（到期将自动触发对话执行）".into(),
        _ if name.starts_with("qioqio.fs.") => "只读访问工作区白名单目录内的目录或文件".into(),
        _ if name.starts_with("qioqio.git.") => "只读查询工作区白名单仓库内的 Git 状态、Diff 或提交记录".into(),
        _ if read_only => "Read-only local QioQio runtime inspection (metadata only)".into(),
        _ => format!("Tool '{}' may access or mutate runtime state", name),
    }
}

fn redact_json_secrets(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut next = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if lower.contains("secret")
                    || lower.contains("token")
                    || lower.contains("password")
                    || lower.contains("api_key")
                    || lower.contains("apikey")
                    || lower == "authorization"
                    || lower == "cookie"
                {
                    next.insert(k.clone(), Value::String("<REDACTED>".into()));
                } else {
                    next.insert(k.clone(), redact_json_secrets(v));
                }
            }
            Value::Object(next)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(redact_json_secrets).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ask_fails_closed_when_offline_and_succeeds_only_on_explicit_allow() {
        let caps = Arc::new(CapabilityStore::in_memory());
        let bus = Arc::new(EventBus::new(64));
        let mgr = ApprovalManager::new(Arc::clone(&caps), Arc::clone(&bus));

        let req = ApprovalRequest {
            capability_kind: "tool".into(),
            capability_id: "tool-native-runtime-status".into(),
            capability_name: "qioqio.runtime.status".into(),
            source: "qioqio".into(),
            parent_mcp_id: None,
            capability_version: "1.0.0:abc".into(),
            revision_at_request: 1,
            agent_id: Some("claude-code".into()),
            site_domain: None,
            session_id: Some("sess-1".into()),
            arguments_summary: summarize_args(&json!({"apiKey": "sk-secret", "host": "a"})),
            side_effects_hint: side_effects_hint_for_tool("native", true, "qioqio.runtime.status"),
        };
        assert!(!req.arguments_summary.contains("sk-secret"));
        assert!(req.arguments_summary.contains("<REDACTED>"));

        // Auto with 0 SSE subscribers MUST fail closed!
        let rejected = mgr
            .request_approval(
                req.clone(),
                None,
                ApprovalMode::Auto {
                    timeout: Duration::from_secs(5),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(rejected.status, ApprovalStatus::DeniedOnce);
        assert!(rejected.message.contains("approval_required"));

        // Explicit wait + timeout fails closed
        let timed = mgr
            .request_approval(
                req.clone(),
                None,
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_millis(25),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(timed.status, ApprovalStatus::TimedOut);

        // Subscribe + AllowOnce succeeds cleanly
        let _rx = bus.subscribe();
        let mgr_decide = Arc::clone(&mgr);
        let fut = tokio::spawn(async move {
            mgr_decide
                .request_approval(
                    req,
                    None,
                    ApprovalMode::Auto {
                        timeout: Duration::from_secs(5),
                    },
                )
                .await
        });
        let approval_id = loop {
            let snap = mgr.snapshot();
            if let Some(first) = snap.pending.first() {
                break first.approval_id.clone();
            }
            tokio::task::yield_now().await;
        };
        mgr.decide(
            &approval_id,
            ApprovalDecisionKind::AllowOnce,
            Some("ok".into()),
        )
        .unwrap();
        let approved = fut.await.unwrap().unwrap();
        assert_eq!(approved.decision, ApprovalDecisionKind::AllowOnce);
    }
}
