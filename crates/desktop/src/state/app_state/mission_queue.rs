//! Mission Queue & Cloud Web Worker snapshot state, critical alert toasts, and control dispatch.

use qioqio_daemon::protocol::{MissionStatus, UnitStatus};

use super::*;
use crate::i18n::tr;
use crate::state::harness_bridge::encode_mission_control_frame;

const MAX_ALERT_KEY_CACHE: usize = 256;

impl DesktopStore {
    fn record_mission_alert_once(&mut self, key: String) -> bool {
        if self.mission_alert_keys.contains(&key) {
            return false;
        }
        if self.mission_alert_keys.len() >= MAX_ALERT_KEY_CACHE {
            self.mission_alert_keys.clear();
        }
        self.mission_alert_keys.insert(key);
        true
    }

    /// Applies an authoritative `MissionSummarySnapshot` from `qioqio-daemon` / `qioqiod`,
    /// updating `active_mission_snapshot` & `cloud_worker_tasks` and surfacing critical alerts.
    pub fn apply_mission_snapshot(&mut self, snapshot: MissionSnapshotSummary) {
        let locale = self.active_locale();

        if let Some(ref mission_id) = snapshot.mission_id {
            if snapshot.status == Some(MissionStatus::Paused) && snapshot.is_budget_exhausted() {
                let key = format!(
                    "mission-paused-budget:{mission_id}:{}:{}",
                    snapshot.total_tokens_used, snapshot.wall_secs_used
                );
                if self.record_mission_alert_once(key) {
                    let detail = if snapshot.title.trim().is_empty() {
                        format!(
                            "tokens {}/{} · wall {}s/{}s",
                            snapshot.total_tokens_used,
                            snapshot.mission_token_budget,
                            snapshot.wall_secs_used,
                            snapshot.mission_wall_budget_secs
                        )
                    } else {
                        format!(
                            "{} · tokens {}/{}",
                            snapshot.title,
                            snapshot.total_tokens_used,
                            snapshot.mission_token_budget
                        )
                    };
                    self.push_toast(
                        ToastLevel::Error,
                        tr(
                            locale,
                            "Mission paused on budget cap",
                            "任务因预算上限已暂停",
                        ),
                        Some(detail),
                    );
                }
            } else if snapshot.status == Some(MissionStatus::Failed) {
                let key = format!("mission-failed:{mission_id}:{}", snapshot.updated_at_ms);
                if self.record_mission_alert_once(key) {
                    self.push_toast(
                        ToastLevel::Error,
                        tr(locale, "Mission failed", "任务执行失败"),
                        (!snapshot.title.trim().is_empty()).then(|| snapshot.title.clone()),
                    );
                }
            }
        }

        for unit in &snapshot.units {
            if unit.status == UnitStatus::BudgetExhausted {
                let key = format!("unit-budget:{}:{}", unit.unit_id, unit.epoch);
                if self.record_mission_alert_once(key) {
                    self.push_toast(
                        ToastLevel::Warning,
                        tr(locale, "Unit budget exhausted", "单元预算已耗尽"),
                        Some(format!("{} (E#{})", unit.title, unit.epoch)),
                    );
                }
            }
        }

        for task in &snapshot.cloud_tasks {
            let status_low = task.status.trim().to_ascii_lowercase();
            let has_untrusted = task.is_untrusted();
            if status_low == "failed" {
                let key = format!("cloud-failed:{}:{}", task.task_id, task.artifact_count);
                if self.record_mission_alert_once(key) {
                    let badge = if task.is_untrusted() {
                        " [untrusted]"
                    } else {
                        ""
                    };
                    self.push_toast(
                        ToastLevel::Error,
                        tr(
                            locale,
                            "Cloud worker task failed",
                            "云端 Worker 任务失败",
                        ),
                        Some(format!(
                            "{} ({}){badge} · {} artifacts",
                            task.task_id, task.kind, task.artifact_count
                        )),
                    );
                }
            } else if status_low == "completed" && has_untrusted && task.artifact_count > 0 {
                let key = format!("cloud-completed:{}:{}", task.task_id, task.artifact_count);
                if self.record_mission_alert_once(key) {
                    self.push_toast(
                        ToastLevel::Warning,
                        tr(
                            locale,
                            "Cloud task completed (untrusted artifacts)",
                            "云端任务完成（含 untrusted 产物）",
                        ),
                        Some(format!(
                            "{} · {} untrusted artifact(s)",
                            task.task_id, task.artifact_count
                        )),
                    );
                }
            }
        }

        self.cloud_worker_tasks = snapshot.cloud_tasks.clone();
        if snapshot.has_mission() {
            if let Some(ref target_uid) = self.summary_expand.mission_steer_unit_id
                && !snapshot.units.iter().any(|u| &u.unit_id == target_uid)
            {
                self.summary_expand.mission_steer_unit_id = None;
            }
            self.active_mission_snapshot = Some(snapshot);
        } else {
            self.summary_expand.mission_steer_unit_id = None;
            self.active_mission_snapshot = None;
        }
    }

    /// Encodes and dispatches a `ClientFrame::MissionControl` frame over `active_harness_bridge`
    /// (recording `last_mission_control_frame` for deterministic verification).
    #[allow(clippy::too_many_arguments)]
    pub fn send_mission_control_command(
        &mut self,
        mission_id: impl Into<String>,
        unit_id: Option<String>,
        action: impl Into<String>,
        release_lock: bool,
        message: Option<String>,
        additional_tokens: Option<u64>,
        additional_wall_secs: Option<u64>,
    ) -> Result<(), String> {
        let frame = encode_mission_control_frame(
            mission_id,
            unit_id,
            action,
            release_lock,
            message,
            additional_tokens,
            additional_wall_secs,
        );
        self.last_mission_control_frame = Some(frame.clone());
        let Some(ref bridge) = self.active_harness_bridge else {
            return Err("No active Harness daemon connection".to_owned());
        };
        let ClientFrame::MissionControl {
            mission_id,
            unit_id,
            action,
            release_lock,
            message,
            additional_tokens,
            additional_wall_secs,
        } = frame
        else {
            unreachable!();
        };
        bridge
            .send_mission_control(
                mission_id,
                unit_id,
                action,
                release_lock,
                message,
                additional_tokens,
                additional_wall_secs,
            )
            .map_err(|e| e.to_string())
    }

    /// Focuses the session/timeline associated with a Mission unit when clicking `Inspect`.
    pub fn inspect_mission_unit(&mut self, unit_id: &str) -> bool {
        let Some(unit) = self
            .active_mission_snapshot
            .as_ref()
            .and_then(|m| m.units.iter().find(|u| u.unit_id == unit_id))
            .cloned()
        else {
            return false;
        };
        self.summary_expand.narrow_overlay_expanded = false;
        if let Some(ref session_id) = unit.session_id
            && !session_id.trim().is_empty()
        {
            if let Some(existing_tid) = self
                .threads
                .iter()
                .find(|t| t.id == *session_id || t.title == format!("Live · {session_id}"))
                .map(|t| t.id.clone())
            {
                self.select_thread(&existing_tid);
            } else {
                self.ensure_live_session_thread(session_id);
            }
            return true;
        }
        let locale = self.active_locale();
        self.push_toast(
            ToastLevel::Info,
            tr(locale, "Unit awaiting session", "单元尚未分配会话"),
            Some(format!("{} · E#{}", unit.title, unit.epoch)),
        );
        false
    }

    /// Opens the Assets Explorer filtered to a Cloud Web Worker task's `untrusted` artifacts.
    pub fn inspect_cloud_task_artifacts(&mut self, task_id: &str, timeline_scroll_y: f32) {
        self.summary_expand.narrow_overlay_expanded = false;
        self.open_assets_explorer(timeline_scroll_y);
        self.set_assets_search_query(task_id.to_owned());
    }
}

use qioqio_daemon::ClientFrame;

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_mission_control(
        &mut self,
        mission_id: String,
        unit_id: Option<String>,
        action: &str,
        release_lock: bool,
        message: Option<String>,
        additional_tokens: Option<u64>,
        additional_wall_secs: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let locale = self.store.active_locale();
        let action_owned = action.to_owned();
        if let Err(err) = self.store.send_mission_control_command(
            mission_id.clone(),
            unit_id.clone(),
            action_owned.clone(),
            release_lock,
            message.clone(),
            additional_tokens,
            additional_wall_secs,
        ) {
            if !self.store.config.use_in_memory_db {
                // Direct `qioqiod` `mission-control.sock` fallback so Mission Queue works even
                // without an attached interactive daemon session bridge.
                let rt = self.store.runtime.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                let frame = ClientFrame::MissionControl {
                    mission_id,
                    unit_id,
                    action: action_owned,
                    release_lock,
                    message,
                    additional_tokens,
                    additional_wall_secs,
                };
                rt.spawn(async move {
                    let res = send_mission_control_via_ipc(frame).await;
                    let _ = tx.send(res);
                });
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    if let Ok(result) = rx.await {
                        let _ = weak.update(cx, |this, cx| {
                            match result {
                                Ok(snap) => {
                                    this.store.apply_mission_snapshot(
                                        crate::domain::MissionSnapshotSummary::from(snap),
                                    );
                                }
                                Err(ipc_err) => {
                                    let loc = this.store.active_locale();
                                    this.store.push_toast(
                                        ToastLevel::Warning,
                                        tr(
                                            loc,
                                            "Mission control unavailable (qioqiod detached)",
                                            "无法发送任务控制指令（后台服务未连接）",
                                        ),
                                        Some(ipc_err),
                                    );
                                }
                            }
                            cx.notify();
                        });
                    }
                })
                .detach();
            } else {
                self.store.push_toast(
                    ToastLevel::Warning,
                    tr(
                        locale,
                        "Mission control unavailable (daemon detached)",
                        "无法发送任务控制指令（后台服务未连接）",
                    ),
                    Some(err),
                );
            }
        }
        cx.notify();
    }

    /// Cancels a single Mission unit (or entire Mission when `unit_id` is `None`).
    pub fn cancel_mission_unit(
        &mut self,
        mission_id: String,
        unit_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_mission_control(
            mission_id,
            unit_id,
            "cancel",
            true,
            None,
            None,
            None,
            cx,
        );
    }

    /// Subscribes/polls the standalone `qioqiod` `mission-control.sock` for the latest
    /// [`MissionSummarySnapshot`] when no interactive `HarnessSessionBridge` is attached.
    pub fn refresh_mission_snapshot_from_ipc(&mut self, cx: &mut Context<Self>) {
        if self.store.config.use_in_memory_db || self.store.active_harness_bridge.is_some() {
            return;
        }
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = tx.send(fetch_mission_snapshot_via_ipc().await);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(snap))) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if this.store.active_harness_bridge.is_none() {
                        this.store.apply_mission_snapshot(
                            crate::domain::MissionSnapshotSummary::from(snap),
                        );
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn pause_mission_unit(
        &mut self,
        mission_id: String,
        unit_id: String,
        release_lock: bool,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_mission_control(
            mission_id,
            Some(unit_id),
            "pause",
            release_lock,
            None,
            None,
            None,
            cx,
        );
    }

    pub fn resume_mission_unit(
        &mut self,
        mission_id: String,
        unit_id: String,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_mission_control(
            mission_id,
            Some(unit_id),
            "resume",
            false,
            None,
            None,
            None,
            cx,
        );
    }

    pub fn steer_mission_unit(
        &mut self,
        mission_id: String,
        unit_id: String,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = message.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        self.store.summary_expand.mission_steer_unit_id = None;
        self.dispatch_mission_control(
            mission_id,
            Some(unit_id),
            "steer",
            false,
            Some(trimmed),
            None,
            None,
            cx,
        );
    }

    pub fn extend_mission_budget(
        &mut self,
        mission_id: String,
        unit_id: Option<String>,
        additional_tokens: Option<u64>,
        additional_wall_secs: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_mission_control(
            mission_id,
            unit_id,
            "extend_budget",
            false,
            None,
            additional_tokens,
            additional_wall_secs,
            cx,
        );
    }

    pub fn inspect_mission_unit(&mut self, unit_id: String, cx: &mut Context<Self>) {
        self.store.inspect_mission_unit(&unit_id);
        cx.notify();
    }

    pub fn inspect_cloud_task_artifacts(&mut self, task_id: String, cx: &mut Context<Self>) {
        self.store.inspect_cloud_task_artifacts(&task_id, 0.0);
        cx.notify();
    }
}

fn mission_control_ipc_endpoint() -> qioqio_daemon::IpcEndpoint {
    let qioqio_home = std::env::var("QIOQIO_HOME").ok();
    let home = std::env::var("HOME").ok();
    qioqio_daemon::default_mission_control_ipc_endpoint(qioqio_home.as_deref(), home.as_deref())
}

async fn send_mission_control_via_ipc(
    frame: ClientFrame,
) -> Result<qioqio_daemon::MissionSummarySnapshot, String> {
    let ep = mission_control_ipc_endpoint();
    let mut attached = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        qioqio_daemon::attach_session(
            qioqio_daemon::AttachTarget::Ipc(ep),
            qioqio_daemon::AttachOptions {
                subscribe_from_seq: u64::MAX,
                ..qioqio_daemon::AttachOptions::default()
            },
        ),
    )
    .await
    .map_err(|_| "Timed out connecting to qioqiod mission control socket".to_owned())?
    .map_err(|e| e.to_string())?;
    attached.send(&frame).await.map_err(|e| e.to_string())?;
    let reply = tokio::time::timeout(std::time::Duration::from_millis(2500), async {
        loop {
            match attached.recv().await {
                Ok(Some(qioqio_daemon::ServerFrame::MissionSummarySnapshot(snap))) => {
                    return Ok(snap);
                }
                Ok(Some(qioqio_daemon::ServerFrame::Error { message, .. })) => {
                    return Err(message);
                }
                Ok(None) => return Err("Mission control socket closed".to_owned()),
                Err(e) => return Err(e.to_string()),
                Ok(Some(_)) => continue,
            }
        }
    })
    .await
    .map_err(|_| "Timed out waiting for mission control reply".to_owned())?;
    let _ = attached.detach().await;
    reply
}

async fn fetch_mission_snapshot_via_ipc(
) -> Result<Option<qioqio_daemon::MissionSummarySnapshot>, String> {
    let ep = mission_control_ipc_endpoint();
    let Ok(Ok(mut attached)) = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        qioqio_daemon::attach_session(
            qioqio_daemon::AttachTarget::Ipc(ep),
            qioqio_daemon::AttachOptions {
                subscribe_from_seq: u64::MAX,
                ..qioqio_daemon::AttachOptions::default()
            },
        ),
    )
    .await
    else {
        return Ok(None);
    };
    let snap = tokio::time::timeout(std::time::Duration::from_millis(250), async {
        loop {
            match attached.recv().await {
                Ok(Some(qioqio_daemon::ServerFrame::MissionSummarySnapshot(snap))) => {
                    return Some(snap);
                }
                Ok(None) | Err(_) => return None,
                Ok(Some(_)) => continue,
            }
        }
    })
    .await
    .ok()
    .flatten();
    let _ = attached.detach().await;
    Ok(snap)
}
