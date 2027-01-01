//! Resolve and invoke the authoritative context compaction owner.

use crate::i18n::tr;

use super::super::super::*;

impl DesktopStore {
    /// Discovers context compaction capability from the active session's actual owner,
    /// execution path, and lifecycle state (never inferred solely from backend enum).
    #[must_use]
    pub fn active_compaction_capability(&self) -> SessionCompactionCapability {
        let Some(tid) = self.active_thread_id.as_deref() else {
            let locale = self.active_locale();
            return SessionCompactionCapability {
                support: CompactionSupport::Unsupported,
                reason: tr(locale, "No active thread.", "当前没有活动会话。").to_owned(),
                can_run_now: false,
                blocked_reason: None,
            };
        };
        self.compaction_capability_for_thread(tid)
    }

    /// Discovers context compaction capability for a specific `thread_id` without requiring it
    /// to be Desktop's currently focused `active_thread_id`.
    #[must_use]
    pub fn compaction_capability_for_thread(&self, thread_id: &str) -> SessionCompactionCapability {
        let locale = self.active_locale();
        let target_th = self.threads.iter().find(|t| t.id == thread_id);
        if target_th.is_some_and(Thread::is_multi_agent_room) {
            return SessionCompactionCapability {
                support: CompactionSupport::Unsupported,
                reason: tr(
                    locale,
                    "Multi-agent rooms manage memory per member; use Member Inspector reset or Lead memory management instead.",
                    "多 Agent 群聊按成员独立维护记忆，请在成员检视器中重置成员或由 Lead 管理成员记忆。",
                )
                .to_owned(),
                can_run_now: false,
                blocked_reason: None,
            };
        }
        let is_active = self.active_thread_id.as_deref() == Some(thread_id);
        let in_flight = self.compaction_in_flight.is_some();
        let is_streaming = target_th.is_some_and(|t| {
            t.status.is_active_work() || self.is_local_session_busy(&t.id)
        });

        if is_active && let Some(bridge) = &self.active_harness_bridge {
            return match bridge.compaction_capability() {
                qioqio_daemon::SessionCapability::Supported => {
                    let blocked_reason = if is_streaming {
                        Some(
                            tr(
                                locale,
                                "Cannot compact while a turn is running; cancel or wait for idle.",
                                "当前有任务正在执行，请等待完成或停止后再压缩上下文。",
                            )
                            .to_owned(),
                        )
                    } else if in_flight {
                        Some(
                            tr(
                                locale,
                                "Compaction already in progress.",
                                "正在执行上下文压缩。",
                            )
                            .to_owned(),
                        )
                    } else {
                        None
                    };
                    SessionCompactionCapability {
                        support: CompactionSupport::Supported,
                        reason: tr(
                            locale,
                            "Authoritative daemon session supports L2 context compaction.",
                            "权威 Daemon 会话支持 L2 上下文压缩。",
                        )
                        .to_owned(),
                        can_run_now: blocked_reason.is_none(),
                        blocked_reason,
                    }
                }
                qioqio_daemon::SessionCapability::Unsupported => SessionCompactionCapability {
                    support: CompactionSupport::Unsupported,
                    reason: tr(
                        locale,
                        "Attached session owner reports context compaction is unsupported.",
                        "已连接的会话所有者声明当前不支持上下文压缩。",
                    )
                    .to_owned(),
                    can_run_now: false,
                    blocked_reason: None,
                },
                qioqio_daemon::SessionCapability::Unknown => SessionCompactionCapability {
                    support: CompactionSupport::Unknown,
                    reason: tr(
                        locale,
                        "Attached session has not advertised compaction capability.",
                        "已连接的会话尚未上报上下文压缩能力。",
                    )
                    .to_owned(),
                    can_run_now: false,
                    blocked_reason: None,
                },
            };
        }

        let backend = self.thread_agent_backend(thread_id);
        if backend != AgentBackend::Native {
            let discovered = self.acp_config_options.contains_key(&backend);
            if discovered {
                return SessionCompactionCapability {
                    support: CompactionSupport::Unsupported,
                    reason: match locale {
                        Locale::EnUs => format!(
                            "{} ACP runtime manages its context window remotely and does not expose compaction.",
                            backend.display_name()
                        ),
                        Locale::ZhCn => format!(
                            "{} ACP 运行时远程管理上下文窗口，未暴露本地压缩命令。",
                            backend.display_name()
                        ),
                    },
                    can_run_now: false,
                    blocked_reason: None,
                };
            }
            if let Some(probe_err) = self.acp_probe_errors.get(&backend) {
                return SessionCompactionCapability {
                    support: CompactionSupport::ProbeFailed,
                    reason: match locale {
                        Locale::EnUs => format!(
                            "{} capability probe failed ({probe_err}); compaction support is unverified.",
                            backend.display_name()
                        ),
                        Locale::ZhCn => format!(
                            "{} 能力探测失败（{probe_err}），暂无法确认是否支持压缩。",
                            backend.display_name()
                        ),
                    },
                    can_run_now: false,
                    blocked_reason: None,
                };
            }
            return SessionCompactionCapability {
                support: CompactionSupport::Unknown,
                reason: match locale {
                    Locale::EnUs => format!(
                        "{} ACP session capabilities are not yet discovered.",
                        backend.display_name()
                    ),
                    Locale::ZhCn => format!(
                        "尚未探测 {} ACP 会话能力，暂不可执行本地压缩。",
                        backend.display_name()
                    ),
                },
                can_run_now: false,
                blocked_reason: None,
            };
        }

        let is_remote_ssh = self.remote_ssh_target_for_thread(thread_id).is_some();
        let live_mode_allowed = !self.config.use_in_memory_db
            || std::env::var("QIOQIO_DESKTOP_LIVE_HARNESS").is_ok();
        let has_harness_bin = is_remote_ssh
            || self
                .live_turn_env_overrides
                .iter()
                .any(|(k, v)| k == "QIOQIO_HARNESS_BIN" && std::path::Path::new(v.trim()).is_file())
            || find_qioqio_harness_bin().is_some();
        if !live_mode_allowed || !has_harness_bin {
            return SessionCompactionCapability {
                support: CompactionSupport::Unsupported,
                reason: tr(
                    locale,
                    "No live `qioqio-harness` session owner is active in this preview store.",
                    "当前预览会话未绑定实时 `qioqio-harness` 运行时，不支持本地伪压缩。",
                )
                .to_owned(),
                can_run_now: false,
                blocked_reason: None,
            };
        }

        if target_th.is_none() {
            return SessionCompactionCapability {
                support: CompactionSupport::Unsupported,
                reason: tr(locale, "No active thread.", "当前没有活动会话。").to_owned(),
                can_run_now: false,
                blocked_reason: None,
            };
        }
        let sdir = self.thread_session_dir(thread_id);
        let has_runtime_events = if is_remote_ssh {
            self.remote_session_info
                .get(thread_id)
                .map(|info| info.has_events)
                .unwrap_or_else(|| {
                    self.timelines
                        .get(thread_id)
                        .is_some_and(|items| !items.is_empty())
                })
        } else {
            sdir.join("events.jsonl").is_file()
        };

        let blocked_reason = if is_streaming {
            Some(
                tr(
                    locale,
                    "Cannot compact while a turn is running; cancel or wait for idle.",
                    "当前有任务正在运行，请等待完成或停止后再执行上下文压缩。",
                )
                .to_owned(),
            )
        } else if in_flight {
            Some(tr(locale, "Compaction already in progress.", "正在执行上下文压缩。").to_owned())
        } else if !has_runtime_events {
            Some(
                tr(
                    locale,
                    "Send a message in this thread before compacting context.",
                    "发送首条消息后即可压缩当前会话上下文。",
                )
                .to_owned(),
            )
        } else {
            None
        };

        SessionCompactionCapability {
            support: CompactionSupport::Supported,
            reason: tr(
                locale,
                "Compacts the active model context while preserving original conversation history.",
                "压缩活动模型上下文，同时完整保留原始对话历史。",
            )
            .to_owned(),
            can_run_now: blocked_reason.is_none(),
            blocked_reason,
        }
    }
}

impl AppState {
    /// Routes context compaction cleanly through the authoritative session owner:
    /// - Attached daemon session -> `ClientFrame::Compact`
    /// - Local Native runtime session -> `qioqio-harness compact --session-dir ... --json`
    ///
    /// Never deletes or alters original `UserMessage` / `AssistantTurn` / attachment / checkpoint
    /// records; appends an independent `TimelineItem::ContextCompaction` only after runtime and
    /// SQLite persistence succeed.
    pub fn request_context_compaction(
        &mut self,
        target_tokens: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            let locale = self.store.active_locale();
            let cap = self.store.active_compaction_capability();
            let msg = cap.blocked_reason.unwrap_or(cap.reason);
            let _ = locale;
            self.store.push_toast(ToastLevel::Warning, msg, None);
            cx.notify();
            return;
        };
        self.request_context_compaction_for_thread(tid, target_tokens, cx);
    }

    /// Invokes context compaction strictly on `tid` without changing Desktop's focused thread.
    pub fn request_context_compaction_for_thread(
        &mut self,
        tid: String,
        target_tokens: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let locale = self.store.active_locale();
        let cap = self.store.compaction_capability_for_thread(&tid);
        if cap.support != CompactionSupport::Supported || !cap.can_run_now {
            let msg = cap.blocked_reason.unwrap_or(cap.reason);
            self.store.push_toast(ToastLevel::Warning, msg, None);
            cx.notify();
            return;
        }

        let is_active = self.store.active_thread_id.as_deref() == Some(tid.as_str());
        let existing_pending = self
            .store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .and_then(|t| t.pending_compaction_request_id.clone());

        if is_active && let Some(bridge) = self.store.active_harness_bridge.clone() {
            let request_id = existing_pending
                .clone()
                .unwrap_or_else(|| format!("compact-req-{}", Uuid::new_v4()));
            if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid) {
                t.pending_compaction_request_id = Some(request_id.clone());
                let clone = t.clone();
                let _ = self.store.db.upsert_thread(&clone);
            }
            self.store.compaction_in_flight = Some(tid.clone());
            if let Err(err) = bridge.compact(target_tokens, Some(request_id)) {
                self.store.compaction_in_flight = None;
                if existing_pending.is_none()
                    && let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid)
                {
                    t.pending_compaction_request_id = None;
                    let clone = t.clone();
                    let _ = self.store.db.upsert_thread(&clone);
                }
                self.store.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Failed sending compact request",
                        "发送上下文压缩指令失败",
                    ),
                    Some(err.to_string()),
                );
            }
            cx.notify();
            return;
        }

        if let Some((host_spec, remote_wd)) = self.store.remote_ssh_target_for_thread(&tid) {
            let request_id =
                existing_pending.unwrap_or_else(|| format!("compact-req-{}", Uuid::new_v4()));
            if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid) {
                t.pending_compaction_request_id = Some(request_id.clone());
                let clone = t.clone();
                let _ = self.store.db.upsert_thread(&clone);
            }
            self.store.compaction_in_flight = Some(tid.clone());
            self.run_remote_compaction_for_thread(
                tid,
                host_spec,
                remote_wd,
                target_tokens,
                request_id,
                cx,
            );
            cx.notify();
            return;
        }

        let session_dir = self.store.thread_session_dir(&tid);
        if let Some(ref pending_req) = existing_pending
            && let Some(proj) =
                read_session_lineage_projection(&self.store.runtime, &session_dir)
            && proj
                .compactions
                .iter()
                .any(|c| c.request_id.as_deref() == Some(pending_req.as_str()))
        {
            self.store
                .reconcile_thread_projection_from_session_dir(&tid, &session_dir);
            let cleared = self
                .store
                .threads
                .iter()
                .find(|t| t.id == tid)
                .is_some_and(|t| t.pending_compaction_request_id.is_none());
            if !cleared {
                self.store.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Runtime compaction committed, but saving Desktop view failed; reopen or retry to resync",
                        "运行时压缩已提交，但保存桌面视图失败；重开会话或重试后将自动同步",
                    ),
                    None,
                );
            }
            cx.notify();
            return;
        }

        let harness_bin = self
            .store
            .live_turn_env_overrides
            .iter()
            .rev()
            .find(|(k, _)| k == "QIOQIO_HARNESS_BIN")
            .map(|(_, v)| std::path::PathBuf::from(v.trim()))
            .filter(|p| p.is_file())
            .or_else(|| {
                self.store
                    .resolved_harness_bin_override
                    .clone()
                    .filter(|p| p.is_file())
            })
            .or_else(find_qioqio_harness_bin);
        let Some(harness_bin) = harness_bin else {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "`qioqio-harness` binary unavailable",
                    "未找到 `qioqio-harness` 可执行文件",
                ),
                None,
            );
            cx.notify();
            return;
        };
        let workdir = self
            .store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .and_then(|t| super::super::super::resolve_thread_workdir(&self.store, t))
            .unwrap_or_else(|| {
                let scratch = DesktopConfig::desktop_home_dir().join("scratch");
                let _ = std::fs::create_dir_all(&scratch);
                scratch
            });

        let request_id =
            existing_pending.unwrap_or_else(|| format!("compact-req-{}", Uuid::new_v4()));
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid) {
            t.pending_compaction_request_id = Some(request_id.clone());
            let clone = t.clone();
            let _ = self.store.db.upsert_thread(&clone);
        }

        let thread_snapshot = self
            .store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .cloned();
        let compact_profile = thread_snapshot
            .as_ref()
            .and_then(|t| t.scenario_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::domain::normalize_desktop_scenario_id);
        let (compact_provider, compact_model, mut extra_env) = match thread_snapshot.as_ref() {
            Some(t) if t.agent_backend == AgentBackend::Native => {
                let route = self.store.resolve_native_harness_route(&t.model_id);
                (route.provider, route.model_id, route.extra_env)
            }
            _ => (None, None, Vec::new()),
        };
        extra_env.extend(self.store.live_turn_env_overrides.iter().cloned());
        self.store.compaction_in_flight = Some(tid.clone());
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let routing = crate::state::HarnessCompactRouting {
                profile: compact_profile.as_deref(),
                provider: compact_provider.as_deref(),
                model: compact_model.as_deref(),
            };
            let _ = tx.send(run_harness_compact_blocking(
                &harness_bin,
                &session_dir,
                &workdir,
                target_tokens,
                Some(request_id.as_str()),
                routing,
                &extra_env,
            ));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let res = match rx.await {
                Ok(outcome) => outcome,
                Err(_) => Err(CompactionInvokeError::UnknownOutcome(
                    "compaction worker dropped before reporting result".to_owned(),
                )),
            };
            let _ = weak.update(cx, |this, cx| {
                this.store.apply_compaction_outcome(&tid, res);
                if this.drain_next_queued_for_thread(&tid, cx) {
                    return;
                }
                cx.notify();
            });
        })
        .detach();
    }
}
