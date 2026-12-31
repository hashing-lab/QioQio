use super::*;

impl DesktopStore {
    /// Returns the persistent per-thread Harness session directory for `tid`.
    #[must_use]
    pub fn thread_session_dir(&self, tid: &str) -> PathBuf {
        let safe_tid = crate::domain::sanitize_schedule_thread_dir_name(tid);
        let base = self
            .config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(DesktopConfig::desktop_home_dir);
        base.join("sessions").join(safe_tid)
    }

    /// Returns the persistent per-thread Harness session directory (`<desktop_home>/sessions/<tid>`).
    #[must_use]
    pub fn active_thread_session_dir(&self) -> Option<PathBuf> {
        self.active_thread_id
            .as_deref()
            .map(|tid| self.thread_session_dir(tid))
    }

    /// Reads real event-tree history from the active thread's `events.jsonl`, if present.
    #[must_use]
    pub fn active_thread_session_events(&self) -> Vec<SessionEventSummary> {
        if self.active_remote_ssh_target().is_some() {
            return self
                .active_thread_id
                .as_deref()
                .and_then(|tid| self.remote_session_events.get(tid))
                .cloned()
                .unwrap_or_default();
        }
        self.active_thread_session_dir()
            .map(|dir| load_thread_session_events(&dir))
            .unwrap_or_default()
    }

    /// Reads real `BlackboardStore` entries from the active workspace or session directory.
    #[must_use]
    pub fn active_blackboard_entries(&self) -> Vec<BlackboardEntrySummary> {
        if let Some(entries) = self.active_thread_id.as_ref().and_then(|id| self.local_blackboard.get(id)) {
            return entries.clone();
        }
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        load_workspace_blackboard_entries(wd.as_deref(), sd.as_deref())
    }

    /// Re-scans local-first Skill & MCP catalogs and syncs enabled skills to `$skill` completion.
    pub fn refresh_local_skills(&mut self) {
        self.refresh_capabilities_catalog();
        let wd = self.active_workdir();
        self.recent_git_commits = wd
            .as_deref()
            .map(|d| git_recent_commits(d, 10))
            .unwrap_or_default();
    }

    /// Creates a real new local Git repository under `$QIOQIO_HOME/projects/<name>` (or
    /// `~/qioqio-projects/<name>`) and opens it directly in the workspace.
    pub fn create_new_git_project(&mut self, raw_name: &str) {
        let base_dir = std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|h| PathBuf::from(h).join("qioqio-projects"))
            .unwrap_or_else(|| DesktopConfig::desktop_home_dir().join("projects"));
        match git_init_new_project(&base_dir, raw_name) {
            Ok(dir) => {
                self.add_project_from_path(&dir);
            }
            Err(err) => {
                let locale = self.active_locale();
                self.push_toast(
                    ToastLevel::Error,
                    crate::i18n::tr(
                        locale,
                        "Could not create Git project",
                        "无法创建 Git 项目",
                    ),
                    Some(err),
                );
            }
        }
    }

    /// Saves a remote daemon WebSocket (`ws://`/`wss://`) or native SSH (`ssh://`) target
    /// (never writes plaintext tokens or passwords into `desktop.toml`).
    pub fn add_remote_daemon_profile(&mut self, name: String, endpoint_url: String) -> bool {
        let trimmed_url = endpoint_url.trim().to_owned();
        if trimmed_url.starts_with("ssh://") {
            if let Err(err) = qioqio_daemon::SshTarget::parse(&trimmed_url) {
                let locale = self.active_locale();
                self.push_toast(
                    ToastLevel::Warning,
                    crate::i18n::tr(
                        locale,
                        "Check SSH target format",
                        "请检查 SSH 目标格式",
                    ),
                    Some(err.to_string()),
                );
                return false;
            }
        } else if !trimmed_url.starts_with("ws://") && !trimmed_url.starts_with("wss://") {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(
                    locale,
                    "Check remote endpoint URL",
                    "请检查远端端点 URL",
                ),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Use ssh://user@host/path, ws://..., or wss://...",
                        "请使用 ssh://user@host/path、ws://... 或 wss://... 格式",
                    )
                    .to_owned(),
                ),
            );
            return false;
        }
        let clean_name = if name.trim().is_empty() {
            trimmed_url.clone()
        } else {
            name.trim().to_owned()
        };
        if let Some(existing) = self
            .config
            .remote_daemons
            .iter_mut()
            .find(|r| r.ws_url == trimmed_url)
        {
            existing.name = clean_name;
        } else {
            self.config.remote_daemons.push(RemoteDaemonProfile {
                name: clean_name,
                ws_url: trimmed_url,
                token_env_var: None,
                remote_binary: None,
            });
        }
        let _ = self.config.save(&self.config_path);
        true
    }

    /// Removes a saved remote daemon profile by index and persists `desktop.toml`.
    pub fn remove_remote_daemon_profile(&mut self, idx: usize) {
        if idx < self.config.remote_daemons.len() {
            self.config.remote_daemons.remove(idx);
            let _ = self.config.save(&self.config_path);
        }
    }

    /// Rewinds the active thread's persistent `JsonlTreeEventLog` head to `event_id`.
    pub fn rewind_active_thread_to_event(&mut self, event_id: &str) -> bool {
        let Some(tid) = self.active_thread_id.clone() else {
            return false;
        };
        if self.is_local_session_busy(&tid) || self.rewind_in_flight.contains(&tid) {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(
                    locale,
                    "Stop the active turn before switching Session Tree HEAD",
                    "请先停止当前执行中的轮次，再切换会话树 HEAD",
                ),
                None,
            );
            return false;
        }
        let Some(dir) = self.active_thread_session_dir() else {
            return false;
        };
        match rollback_thread_session_to(&self.runtime, &dir, event_id) {
            Ok(()) => {
                self.reconcile_thread_projection_from_runtime(&tid);
                let locale = self.active_locale();
                self.push_toast(
                    ToastLevel::Success,
                    crate::i18n::tr(locale, "Session tree rewound", "会话树已回退"),
                    Some(match locale {
                        crate::i18n::Locale::EnUs => format!("Head moved to event {event_id}"),
                        crate::i18n::Locale::ZhCn => format!("当前节点已回退至事件 {event_id}"),
                    }),
                );
                true
            }
            Err(err) => {
                let locale = self.active_locale();
                self.push_toast(
                    ToastLevel::Error,
                    crate::i18n::tr(locale, "Could not rewind session", "会话回退失败"),
                    Some(err),
                );
                false
            }
        }
    }

    /// Returns dynamically discovered ACP model choices for a specific `backend`, if any.
    #[must_use]
    pub fn dynamic_acp_models_for_backend(&self, backend: AgentBackend) -> Vec<AcpConfigChoice> {
        let Some(opts) = self.acp_config_options.get(&backend) else {
            return Vec::new();
        };
        opts.iter()
            .find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
            .map(|o| o.choices.clone())
            .unwrap_or_default()
    }

    /// Returns dynamically discovered ACP model choices for the currently active backend, if any.
    #[must_use]
    pub fn dynamic_acp_models_for_active_backend(&self) -> Vec<AcpConfigChoice> {
        self.dynamic_acp_models_for_backend(self.active_agent_backend)
    }

    /// Returns `true` when `raw_model_id` is backed by a ready non-Antigravity provider or OAuth
    /// subscription in the unified `qioqiod` Gateway pool.
    #[must_use]
    pub fn has_gateway_pool_model(&self, raw_model_id: &str) -> bool {
        let clean = raw_model_id.trim();
        if clean.is_empty()
            || crate::infra::env_check::is_forbidden_abuse_provider_id(clean)
        {
            return false;
        }
        let mut ready_ids = std::collections::HashSet::new();
        for p in &self.live_providers {
            if p.enabled
                && !p.health.eq_ignore_ascii_case("down")
                && (p.key_stored || p.is_local())
                && !crate::infra::env_check::is_forbidden_abuse_provider_id(&p.id)
                && !crate::infra::env_check::is_forbidden_abuse_provider_id(&p.name)
            {
                ready_ids.insert(p.id.as_str());
                if p.discovered_models
                    .as_ref()
                    .is_some_and(|ms| ms.iter().any(|m| m == clean))
                {
                    return true;
                }
            }
        }
        for s in &self.live_subscriptions {
            if s.enabled
                && s.token_stored
                && !crate::infra::env_check::is_forbidden_abuse_provider_id(&s.id)
                && !crate::infra::env_check::is_forbidden_abuse_provider_id(&s.adapter_id)
            {
                ready_ids.insert(s.id.as_str());
                ready_ids.insert(s.adapter_id.as_str());
                if s.available_models.iter().any(|m| m == clean)
                    || s.discovered_models
                        .iter()
                        .any(|m| m.available && m.id == clean)
                {
                    return true;
                }
            }
        }
        !ready_ids.is_empty()
            && self.live_model_catalog.iter().any(|m| {
                m.enabled
                    && m.id == clean
                    && (m.providers.is_empty()
                        || m.providers.iter().any(|pid| ready_ids.contains(pid.as_str())))
            })
    }

    /// Finds the non-Antigravity ACP backend that natively owns `raw_model_id` (for example
    /// ZCode's `account:bigmodel-individual-coding-plan\GLM-5.3-Flash`).
    /// Hard redline: NEVER returns `AgentBackend::AcpAntigravity`.
    #[must_use]
    pub fn find_cross_acp_model_owner(&self, raw_model_id: &str) -> Option<AgentBackend> {
        let clean = raw_model_id.trim();
        if clean.is_empty()
            || crate::infra::env_check::is_forbidden_abuse_provider_id(clean)
        {
            return None;
        }
        [
            AgentBackend::AcpZcode,
            AgentBackend::AcpCodeBuddy,
            AgentBackend::AcpClaudeCode,
            AgentBackend::AcpCodex,
            AgentBackend::AcpPi,
        ]
        .into_iter()
        .find(|&backend| {
            self.dynamic_acp_models_for_backend(backend)
                .iter()
                .any(|c| c.value == clean)
        })
    }

    /// Heals legacy persisted threads that stored fabricated `.worktrees/<slug>` relative paths
    /// without a real directory on disk back to `WorkspaceStrategy::Local`.
    /// Real worktrees (absolute or existing on disk) are preserved untouched.
    pub fn reconcile_phantom_legacy_worktrees(&mut self) -> usize {
        let proj_roots: HashMap<String, PathBuf> = self
            .projects
            .iter()
            .filter_map(|p| resolve_existing_dir(&p.root_path).map(|d| (p.id.clone(), d)))
            .collect();
        let mut healed = 0usize;
        for t in &mut self.threads {
            let is_phantom = match &t.workspace_strategy {
                WorkspaceStrategy::Worktree { path, .. } if path.starts_with(".worktrees/") => {
                    let exists = resolve_existing_dir(path).is_some()
                        || proj_roots
                            .get(&t.project_id)
                            .is_some_and(|root| root.join(path).is_dir());
                    !exists
                }
                _ => false,
            };
            if is_phantom {
                t.workspace_strategy = WorkspaceStrategy::Local;
                let _ = self.db.upsert_thread(t);
                healed += 1;
            }
        }
        if healed > 0 {
            tracing::info!(
                healed,
                "reconciled phantom legacy .worktrees/* threads back to Local"
            );
        }
        healed
    }
}
